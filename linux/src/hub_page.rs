//! A hub's page, as the Mac app's `HubPage`: how current its copy of each host is, with their
//! sessions; for its owners a Secrets tab, each set with the hosts it is granted to and the
//! secrets in it, and the latest fetches. Owners create and delete sets, add, replace and
//! delete secrets, and grant a set to the hub's hosts or revoke it. A value is typed into a
//! password field and never shown again.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    CommandBody, CommandResult, HostId, Role, SecretAccess, SecretInfo, SecretSet, SecretValue,
    SessionStatus, Timestamp,
};

use crate::design::{self, DestructiveAction, Kind, Scope, Tone};
use crate::name_label::NameLabel;
use crate::session_view::Sender;

/// A batch at most this old when it arrives is caught up, in seconds.
const TOLERANCE: i64 = 5 * 60;

/// How current a hub's copy of a host is: caught up, or how far behind and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Freshness {
    CaughtUp,
    /// The host is offline; what it did since then is not backed up yet.
    Offline {
        since: Timestamp,
    },
    /// Its latest batch arrived this many seconds after its newest event.
    Lagging(i64),
}

/// A span as a freshness says it: "3 min", "6 h", "2 d".
pub fn span(seconds: i64) -> String {
    match seconds {
        ..60 => "1 min".to_owned(),
        60..3600 => format!("{} min", seconds / 60),
        3600..86_400 => format!("{} h", seconds / 3600),
        _ => format!("{} d", seconds / 86_400),
    }
}

/// "3 min. ago", as the Mac says a time past.
pub fn ago(at: Timestamp, now: Timestamp) -> String {
    let seconds = (now.as_second() - at.as_second()).max(0);
    match seconds {
        ..60 => "now".to_owned(),
        60..3600 => format!("{} min. ago", seconds / 60),
        3600..86_400 => format!("{} hr. ago", seconds / 3600),
        86_400..172_800 => "1 day ago".to_owned(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

impl Freshness {
    fn new(online: bool, last_seen: Timestamp, lag_ms: Option<u64>) -> Self {
        let lag = lag_ms.map(|ms| i64::try_from(ms / 1000).unwrap_or(i64::MAX));
        if !online {
            Self::Offline { since: last_seen }
        } else if let Some(lag) = lag.filter(|lag| *lag > TOLERANCE) {
            Self::Lagging(lag)
        } else {
            Self::CaughtUp
        }
    }

    /// How far behind, in seconds; 0 when caught up.
    pub fn behind(&self, now: Timestamp) -> i64 {
        match self {
            Self::CaughtUp => 0,
            Self::Offline { since } => (now.as_second() - since.as_second()).max(0),
            Self::Lagging(lag) => *lag,
        }
    }

    /// "Caught up" or "6 h behind".
    pub fn label(&self, now: Timestamp) -> String {
        match self {
            Self::CaughtUp => "Caught up".to_owned(),
            _ => format!("{} behind", span(self.behind(now))),
        }
    }

    /// Why a host is behind, for its "Why?"; `None` when it is caught up.
    pub fn why(&self, host: &str, now: Timestamp) -> Option<String> {
        match self {
            Self::CaughtUp => None,
            Self::Offline { .. } => Some(format!(
                "{host} has not reached the hub for {}, so the sessions it ran since are not \
                 backed up yet. It catches up by itself once it is online again.",
                span(self.behind(now))
            )),
            Self::Lagging(lag) => Some(format!(
                "The last batch from {host} was {} old when the hub stored it: {host} is still \
                 sending what it ran while it could not reach the hub. It is caught up once its \
                 batches arrive within minutes.",
                span(*lag)
            )),
        }
    }
}

/// A host the hub backs up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub id: HostId,
    pub name: String,
    pub online: bool,
    pub sessions: usize,
    /// Its projects with the most sessions, at most three: "trip1 3 · herder 1".
    pub top_projects: String,
    pub freshness: Freshness,
    /// When the hub stored its latest batch, once it has stored one since it started.
    pub last_batch: Option<Timestamp>,
}

/// A hub's status and statistics, from what it lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubStats {
    pub host_id: HostId,
    pub name: String,
    pub connection: ConnectionState,
    pub hosts: Vec<Host>,
    /// Whether this device's user owns the hub.
    pub owned: bool,
    pub sessions: usize,
    pub idle: usize,
    pub archived: usize,
    pub storage_bytes: Option<u64>,
    pub now: Timestamp,
}

impl HubStats {
    /// `None` unless the machine is a hub.
    pub fn new(machine: &Machine, now: Timestamp) -> Option<Self> {
        if !crate::hub::is_hub(machine) {
            return None;
        }
        let count = |status: SessionStatus| {
            machine
                .sessions
                .iter()
                .filter(|head| head.status == status)
                .count()
        };
        let project_name = |id: &herder_protocol::ProjectId| {
            machine
                .projects
                .iter()
                .find(|p| &p.project_id == id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| {
                    let id = id.to_string();
                    id.rsplit('/').next().unwrap_or(&id).to_owned()
                })
        };
        let mut hosts: Vec<Host> = machine
            .hosts
            .iter()
            .map(|host| {
                let own: Vec<_> = machine
                    .sessions
                    .iter()
                    .filter(|head| head.host_id.as_ref() == Some(&host.host_id))
                    .collect();
                let mut projects: Vec<(String, usize)> = Vec::new();
                for id in own.iter().filter_map(|head| head.project_id.as_ref()) {
                    let name = project_name(id);
                    match projects.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, count)) => *count += 1,
                        None => projects.push((name, 1)),
                    }
                }
                projects.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then(a.0.to_lowercase().cmp(&b.0.to_lowercase()))
                });
                let replication = machine
                    .hub
                    .as_ref()
                    .and_then(|hub| hub.hosts.iter().find(|r| r.host_id == host.host_id));
                let lag = replication.and_then(|r| r.lag_ms);
                Host {
                    id: host.host_id.clone(),
                    name: host.host_name.clone(),
                    online: host.online,
                    sessions: own.len(),
                    top_projects: projects
                        .iter()
                        .take(3)
                        .map(|(name, count)| format!("{name} {count}"))
                        .collect::<Vec<_>>()
                        .join(" · "),
                    freshness: Freshness::new(host.online, host.last_seen, lag),
                    // The batch's newest event is the newest stored, and it arrived `lag`
                    // after it.
                    last_batch: replication.and_then(|r| {
                        let lag = i64::try_from(r.lag_ms? / 1000).ok()?;
                        Timestamp::from_second(r.last_event_at?.as_second() + lag).ok()
                    }),
                }
            })
            .collect();
        hosts.sort_by_key(|h| h.name.to_lowercase());
        Some(Self {
            host_id: machine.host_id.clone(),
            name: machine.name.clone(),
            connection: machine.connection.clone(),
            hosts,
            owned: machine.role == Some(Role::Owner),
            sessions: machine.sessions.len(),
            idle: count(SessionStatus::Idle),
            archived: count(SessionStatus::Archived),
            storage_bytes: machine.hub.as_ref().map(|hub| hub.storage_bytes),
            now,
        })
    }

    /// "Connected · backing up 2 hosts · last batch 3 min. ago".
    pub fn status(&self) -> String {
        let connection = match self.connection {
            ConnectionState::Connected => "Connected",
            ConnectionState::Connecting => "Connecting…",
            ConnectionState::Disconnected { .. } => "Offline",
        };
        let backing = match self.hosts.len() {
            1 => "backing up 1 host".to_owned(),
            n => format!("backing up {n} hosts"),
        };
        let mut parts = vec![connection.to_owned(), backing];
        if let Some(last) = self.hosts.iter().filter_map(|h| h.last_batch).max() {
            parts.push(format!("last batch {}", ago(last, self.now)));
        }
        parts.join(" · ")
    }

    /// "245 MB", as the Mac counts bytes.
    pub fn size(&self) -> Option<String> {
        self.storage_bytes.map(|bytes| match bytes {
            ..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
            1_000_000..1_000_000_000 => format!("{} MB", (bytes + 500_000) / 1_000_000),
            _ => format!("{:.1} GB", bytes as f64 / 1e9),
        })
    }
}

/// Why `name` cannot name a set, as the hub checks it.
pub fn set_name_problem(name: &str) -> Option<&'static str> {
    let valid = (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--");
    (!valid).then_some(
        "A set's name is lowercase letters, digits and single hyphens, such as prod or \
         coingate-prod.",
    )
}

/// Whether `name` may name a secret, as an environment variable.
pub fn is_valid_secret_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| !c.is_ascii_digit())
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// What a hub said of its secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Load<T> {
    Asking,
    Loaded(T),
    Failed(String),
}

/// The tabs an owner sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Overview,
    Secrets,
}

/// The open page. Cheap to clone.
// screen: hub-page
#[derive(Clone)]
pub struct HubPage {
    root: gtk::Box,
    state: Rc<RefCell<PageState>>,
    /// The person's agent's settings, under the overview.
    agent: crate::personal_agent::Settings,
}

struct PageState {
    hub: HostId,
    sender: Option<Sender>,
    /// Hub's Remote access card for this hub, drawn by Hub.
    remote: Option<Rc<dyn Fn() -> gtk::Widget>>,
    machine: Option<Machine>,
    list: Load<(Vec<SecretSet>, Vec<SecretInfo>)>,
    audit: Load<Vec<SecretAccess>>,
    tab: Tab,
    error: Option<String>,
    /// What the Remote access card says, to draw it again when that changes.
    card: String,
    drawn: Option<String>,
}

impl HubPage {
    pub fn new(
        hub: HostId,
        sender: Option<Sender>,
        remote: Rc<dyn Fn() -> gtk::Widget>,
        on_agent: Option<Rc<dyn Fn(herder_protocol::PersonalAgent)>>,
    ) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 18);
        root.set_margin_top(18);
        root.set_margin_bottom(24);
        Self {
            agent: crate::personal_agent::Settings::new(hub.clone(), sender.clone(), on_agent),
            root,
            state: Rc::new(RefCell::new(PageState {
                hub,
                sender,
                remote: Some(remote),
                machine: None,
                list: Load::Asking,
                audit: Load::Asking,
                tab: Tab::Overview,
                error: None,
                card: String::new(),
                drawn: None,
            })),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn hub(&self) -> HostId {
        self.state.borrow().hub.clone()
    }

    /// Takes the hub as it is now, and what its Remote access card says, redrawing when what
    /// is drawn changed.
    pub fn show(&self, machine: &Machine, card: &str) {
        // The agent is asked for once the page first has its hub.
        if self.state.borrow().machine.is_none() && machine.person_id.is_some() {
            self.agent.load(machine.role);
        }
        {
            let mut state = self.state.borrow_mut();
            state.machine = Some(machine.clone());
            state.card = card.to_owned();
        }
        self.redraw();
    }

    fn redraw(&self) {
        let Some(machine) = self.state.borrow().machine.clone() else {
            return;
        };
        let now = Timestamp::now();
        let Some(stats) = HubStats::new(&machine, now) else {
            return;
        };
        let key = {
            let state = self.state.borrow();
            let mut seen = stats.clone();
            seen.now = Timestamp::UNIX_EPOCH;
            format!(
                "{seen:?} {:?} {:?} {:?} {:?} {}",
                state.list, state.audit, state.tab, state.error, state.card
            )
        };
        if self.state.borrow().drawn.as_ref() == Some(&key) {
            return;
        }
        self.state.borrow_mut().drawn = Some(key);
        while let Some(child) = self.root.first_child() {
            self.root.remove(&child);
        }
        let name = NameLabel::new(&stats.name, &["title-2"]);
        let status = gtk::Label::builder()
            .label(stats.status())
            .xalign(0.0)
            .wrap(true)
            .build();
        status.add_css_class("dim-label");
        let heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
        heading.append(&name);
        heading.append(&status);
        self.root.append(&heading);
        let tab = self.state.borrow().tab;
        if stats.owned {
            self.root.append(&self.tabs(tab));
        }
        match tab {
            Tab::Secrets if stats.owned => {
                for widget in self.secrets(&machine) {
                    self.root.append(&widget);
                }
            }
            _ => {
                for widget in self.overview(&stats) {
                    self.root.append(&widget);
                }
            }
        }
    }

    /// Overview and Secrets, as toggle buttons linked together.
    fn tabs(&self, tab: Tab) -> gtk::Box {
        let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tabs.add_css_class("linked");
        tabs.set_halign(gtk::Align::Start);
        let overview = gtk::ToggleButton::builder()
            .label("Overview")
            .active(tab == Tab::Overview)
            .build();
        let secrets = gtk::ToggleButton::builder()
            .label("Secrets")
            .active(tab == Tab::Secrets)
            .group(&overview)
            .build();
        for (button, picked) in [(&overview, Tab::Overview), (&secrets, Tab::Secrets)] {
            let page = self.clone();
            button.connect_toggled(move |button| {
                if button.is_active() && page.state.borrow().tab != picked {
                    page.state.borrow_mut().tab = picked;
                    if picked == Tab::Secrets {
                        page.reload();
                    }
                    page.redraw();
                }
            });
            tabs.append(button);
        }
        tabs
    }

    /// The hub's sessions and size as badges, then a row per host with how current the
    /// hub's copy of it is; then its remote access.
    fn overview(&self, stats: &HubStats) -> Vec<gtk::Widget> {
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let mut said = vec![match stats.sessions {
            1 => "1 session".to_owned(),
            n => format!("{n} sessions"),
        }];
        if stats.idle > 0 {
            said.push(format!("{} idle", stats.idle));
        }
        if stats.archived > 0 {
            said.push(format!("{} archived", stats.archived));
        }
        said.extend(stats.size());
        for text in said {
            chips.append(&design::badge(&text, None, Tone::Neutral));
        }
        let hosts = design::group("Hosts", None);
        if stats.hosts.is_empty() {
            hosts.set_description(Some(
                "No host backs up to this hub yet. Link one from its machine's Backup settings.",
            ));
        }
        for host in &stats.hosts {
            hosts.add(&host_row(host, stats.now));
        }
        let mut widgets: Vec<gtk::Widget> = vec![chips.upcast(), hosts.upcast()];
        // A person's own agent; a device the hub does not know as a person has none.
        if self
            .state
            .borrow()
            .machine
            .as_ref()
            .is_some_and(|machine| machine.person_id.is_some())
        {
            widgets.push(self.agent.widget().clone().upcast());
        }
        if stats.owned
            && let Some(remote) = self.state.borrow().remote.clone()
        {
            widgets.push(remote());
        }
        widgets
    }

    /// Asks the hub for its sets and secrets, and its latest fetches.
    fn reload(&self) {
        let (sender, hub) = {
            let state = self.state.borrow();
            (state.sender.clone(), state.hub.clone())
        };
        let Some(sender) = sender else {
            return;
        };
        let page = self.clone();
        glib::spawn_future_local(async move {
            let list = match sender(hub.clone(), CommandBody::ListSecrets).await {
                Ok(CommandResult::Secrets { sets, secrets }) => Load::Loaded((sets, secrets)),
                Ok(_) => Load::Failed("the hub did not list its secrets".to_owned()),
                Err(err) => Load::Failed(err),
            };
            let audit = match sender(hub, CommandBody::ListSecretAudit { before: None }).await {
                Ok(CommandResult::SecretAudit { entries }) => Load::Loaded(entries),
                Ok(_) => Load::Failed("the hub did not list its secrets' fetches".to_owned()),
                Err(err) => Load::Failed(err),
            };
            {
                let mut state = page.state.borrow_mut();
                state.list = list;
                state.audit = audit;
            }
            page.redraw();
        });
    }

    /// Sends `command`, then asks for the lists again; a refusal shows under them.
    fn change(&self, command: CommandBody) {
        let (sender, hub) = {
            let state = self.state.borrow();
            (state.sender.clone(), state.hub.clone())
        };
        let Some(sender) = sender else {
            return;
        };
        let page = self.clone();
        glib::spawn_future_local(async move {
            let result = sender(hub, command).await;
            page.state.borrow_mut().error = result.err();
            page.reload();
        });
    }

    /// The sets, each with its secrets, a field that creates one, and the latest fetches.
    fn secrets(&self, machine: &Machine) -> Vec<gtk::Widget> {
        let state = self.state.borrow();
        let mut widgets: Vec<gtk::Widget> = Vec::new();
        let heading = adw::PreferencesGroup::builder()
            .title("Secrets")
            .description("Values are never shown again; replace one to change it.")
            .build();
        widgets.push(heading.clone().upcast());
        match &state.list {
            Load::Asking => {
                heading.add(&gtk::Spinner::builder().spinning(true).build());
            }
            Load::Failed(why) => {
                let label = caption(why);
                label.add_css_class("error");
                heading.add(&label);
            }
            Load::Loaded((sets, secrets)) => {
                if sets.is_empty() {
                    heading.add(&caption(
                        "No sets yet. A set groups secrets you grant to hosts together; create \
                         one below.",
                    ));
                }
                for set in sets {
                    let inside: Vec<&SecretInfo> =
                        secrets.iter().filter(|s| s.set == set.name).collect();
                    widgets.push(self.set_card(set, &inside, machine).upcast());
                }
                widgets.push(self.new_set().upcast());
            }
        }
        if let Some(error) = &state.error {
            let label = caption(error);
            label.add_css_class("error");
            widgets.push(label.upcast());
        }
        widgets.push(self.audit(&state.audit, machine).upcast());
        widgets
    }

    /// A set: the hosts it is granted to, each a switch, and its secrets.
    fn set_card(
        &self,
        set: &SecretSet,
        secrets: &[&SecretInfo],
        machine: &Machine,
    ) -> adw::PreferencesGroup {
        let add = design::button("Add secret…", Kind::Ghost);
        {
            let (page, set) = (self.clone(), set.name.clone());
            add.connect_clicked(move |button| page.editor(button, &set, None));
        }
        let group = design::group(&set.name, Some(&add));
        group.set_description(Some(&match secrets.len() {
            1 => "1 secret".to_owned(),
            n => format!("{n} secrets"),
        }));
        // The hub's hosts, then any the set is granted to that the hub no longer lists.
        let mut hosts: Vec<(HostId, String)> = machine
            .hosts
            .iter()
            .map(|h| (h.host_id.clone(), h.host_name.clone()))
            .collect();
        for granted in &set.hosts {
            if !hosts.iter().any(|(id, _)| id == granted) {
                hosts.push((granted.clone(), granted.to_string()));
            }
        }
        let granted = adw::ExpanderRow::builder()
            .title("Granted to")
            .subtitle(if hosts.is_empty() {
                "No host backs up to this hub yet.".to_owned()
            } else {
                let names: Vec<String> = hosts
                    .iter()
                    .filter(|(id, _)| set.hosts.contains(id))
                    .map(|(_, name)| name.clone())
                    .collect();
                if names.is_empty() {
                    "No host yet".to_owned()
                } else {
                    crate::directory::list(&names)
                }
            })
            .build();
        for (host, name) in hosts {
            let on = set.hosts.contains(&host);
            let row = adw::SwitchRow::builder()
                .title(glib::markup_escape_text(&name))
                .active(on)
                .build();
            let (page, set) = (self.clone(), set.name.clone());
            row.connect_active_notify(move |row| {
                let command = if row.is_active() {
                    CommandBody::GrantSecretSet {
                        set: set.clone(),
                        host_id: host.clone(),
                        host_use: false,
                        assertion: None,
                    }
                } else {
                    CommandBody::RevokeSecretSet {
                        set: set.clone(),
                        host_id: host.clone(),
                        host_use: false,
                        assertion: None,
                    }
                };
                row.set_sensitive(false);
                page.change(command);
            });
            granted.add_row(&row);
        }
        group.add(&granted);
        if secrets.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title("No secrets in this set.")
                    .css_classes(["dim-label"])
                    .build(),
            );
        }
        for secret in secrets {
            group.add(&self.secret_row(secret, &machine.name));
        }
        let delete = design::button("Delete set…", Kind::Danger);
        delete.set_halign(gtk::Align::Start);
        delete.set_margin_top(12);
        {
            let (page, set, count, hub) = (
                self.clone(),
                set.name.clone(),
                secrets.len(),
                machine.name.clone(),
            );
            delete.connect_clicked(move |button| {
                let mut consequences =
                    vec!["Hosts it is granted to no longer get its secrets.".to_owned()];
                if count > 0 {
                    consequences.insert(
                        0,
                        match count {
                            1 => "Its secret is deleted with it.".to_owned(),
                            n => format!("Its {n} secrets are deleted with it."),
                        },
                    );
                }
                let action = DestructiveAction {
                    verb: "Delete".to_owned(),
                    object: "secret set".to_owned(),
                    identity: set.clone(),
                    detail: String::new(),
                    scope: Scope::Hub(hub.clone()),
                    preposition: "from".to_owned(),
                    consequences,
                    recovery: None,
                    irreversible: Some("The values cannot be shown or restored.".to_owned()),
                };
                page.confirm(
                    button,
                    &action,
                    CommandBody::DeleteSecretSet {
                        set: set.clone(),
                        assertion: None,
                    },
                );
            });
        }
        group.add(&delete);
        group
    }

    /// A secret: its name, what it is for, and when it was last saved; never its value.
    fn secret_row(&self, secret: &SecretInfo, hub: &str) -> adw::ActionRow {
        let updated = format!("Updated {}", ago(secret.updated_at, Timestamp::now()));
        let subtitle = if secret.description.is_empty() {
            updated
        } else {
            format!("{} · {updated}", secret.description)
        };
        let replace = design::icon_button("view-refresh-symbolic", "Replace value…");
        let delete = design::icon_button("user-trash-symbolic", "Delete secret…");
        {
            let (page, secret) = (self.clone(), secret.clone());
            replace.connect_clicked(move |button| {
                page.editor(button, &secret.set, Some(&secret));
            });
        }
        {
            let (page, secret, hub) = (self.clone(), secret.clone(), hub.to_owned());
            delete.connect_clicked(move |button| {
                let action = DestructiveAction {
                    verb: "Delete".to_owned(),
                    object: "secret".to_owned(),
                    identity: secret.name.clone(),
                    detail: format!("In the set {}", secret.set),
                    scope: Scope::Hub(hub.clone()),
                    preposition: "from".to_owned(),
                    consequences: vec![
                        "Sessions on the hosts granted its set no longer get its value.".to_owned(),
                    ],
                    recovery: None,
                    irreversible: Some("The value cannot be shown or restored.".to_owned()),
                };
                page.confirm(
                    button,
                    &action,
                    CommandBody::DeleteSecret {
                        set: secret.set.clone(),
                        name: secret.name.clone(),
                        assertion: None,
                    },
                );
            });
        }
        design::data_row(
            &secret.name,
            &subtitle,
            &design::mark(Some("dialog-password-symbolic"), ""),
            &[replace.upcast(), delete.upcast()],
            false,
        )
    }

    /// A field that creates a set.
    fn new_set(&self) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("New set")
            .description("Lowercase letters, digits and hyphens, such as prod or coingate-prod.")
            .build();
        let entry = adw::EntryRow::builder().title("prod").build();
        entry.add_css_class("mono");
        let create = gtk::Button::builder()
            .label("Create")
            .valign(gtk::Align::Center)
            .sensitive(false)
            .build();
        {
            let create = create.clone();
            entry.connect_changed(move |entry| {
                create.set_sensitive(!entry.text().trim().is_empty())
            });
        }
        let page = self.clone();
        let typed = entry.clone();
        create.connect_clicked(move |_| {
            let name = typed.text().trim().to_owned();
            if let Some(problem) = set_name_problem(&name) {
                page.state.borrow_mut().error = Some(problem.to_owned());
                page.redraw();
                return;
            }
            page.change(CommandBody::CreateSecretSet {
                set: name,
                assertion: None,
            });
        });
        entry.add_suffix(&create);
        group.add(&entry);
        group
    }

    /// The latest fetches: which host's session read which secret, when.
    fn audit(&self, audit: &Load<Vec<SecretAccess>>, machine: &Machine) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("Recent access")
            .build();
        match audit {
            Load::Asking => {}
            Load::Failed(why) => {
                let label = caption(why);
                label.add_css_class("error");
                group.add(&label);
            }
            Load::Loaded(entries) if entries.is_empty() => {
                group.add(&caption("No session has fetched a secret yet."));
            }
            Load::Loaded(entries) => {
                let now = Timestamp::now();
                for entry in entries {
                    let host = machine
                        .hosts
                        .iter()
                        .find(|h| h.host_id == entry.host_id)
                        .map_or(entry.host_id.to_string(), |h| h.host_name.clone());
                    let by = entry
                        .session_id
                        .as_ref()
                        .map(ToString::to_string)
                        .or_else(|| entry.purpose.clone())
                        .unwrap_or_default();
                    let when = caption(&ago(entry.at, now));
                    when.set_wrap(false);
                    when.add_css_class("ds-status");
                    group.add(&design::data_row(
                        &format!("{}/{}", entry.set, entry.name),
                        &format!("{host} · {by}"),
                        &design::mark(Some("dialog-password-symbolic"), ""),
                        &[when.upcast()],
                        false,
                    ));
                }
            }
        }
        group
    }

    /// Asks before `command` deletes what `action` names.
    fn confirm(&self, anchor: &gtk::Button, action: &DestructiveAction, command: CommandBody) {
        let page = self.clone();
        design::confirm_destructive(anchor, action, move || page.change(command.clone()));
    }

    /// Adds a secret to `set`, or replaces `replacing`: its name, description and value,
    /// typed or read from a file. The value is gone once saved, or refused.
    fn editor(&self, anchor: &gtk::Button, set: &str, replacing: Option<&SecretInfo>) {
        let name = adw::EntryRow::builder().title("Name").build();
        name.add_css_class("mono");
        let description = adw::EntryRow::builder()
            .title("Description, such as deploys to staging")
            .build();
        let value = adw::PasswordEntryRow::builder().title("Value").build();
        if let Some(secret) = replacing {
            name.set_text(&secret.name);
            name.set_sensitive(false);
            description.set_text(&secret.description);
        }
        let from_file: Rc<RefCell<Option<(String, String)>>> = Rc::default();
        let file = gtk::Button::builder()
            .label("Add from file…")
            .valign(gtk::Align::Center)
            .build();
        file.add_css_class("flat");
        {
            let (from_file, value) = (Rc::clone(&from_file), value.clone());
            file.connect_clicked(move |button| {
                let dialog = gtk::FileDialog::builder().title("Choose a file").build();
                let (from_file, value) = (Rc::clone(&from_file), value.clone());
                let window = button.root().and_downcast::<gtk::Window>();
                dialog.open(window.as_ref(), gio::Cancellable::NONE, move |picked| {
                    let Ok(file) = picked else {
                        return;
                    };
                    let Ok((bytes, _)) = file.load_contents(gio::Cancellable::NONE) else {
                        return;
                    };
                    if bytes.len() > 64 * 1024 {
                        return;
                    }
                    let Ok(text) = String::from_utf8(bytes.to_vec()) else {
                        return;
                    };
                    let named = file
                        .basename()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    value.set_text("");
                    value.set_title(&format!("From {named} ({} B)", text.len()));
                    *from_file.borrow_mut() = Some((named, text));
                });
            });
        }
        value.add_suffix(&file);
        let group = adw::PreferencesGroup::builder()
            .description(if replacing.is_some() {
                "The value it holds now is never shown."
            } else {
                "The value is never shown again once saved."
            })
            .build();
        group.add(&name);
        group.add(&description);
        group.add(&value);
        let message = caption("");
        message.add_css_class("error");
        message.set_visible(false);
        group.add(&message);
        let content = adw::PreferencesPage::new();
        content.add(&group);
        let save = gtk::Button::with_label(if replacing.is_some() {
            "Replace"
        } else {
            "Save"
        });
        save.add_css_class("suggested-action");
        let title = match replacing {
            Some(secret) => format!("Replace {}", secret.name),
            None => "Add secret".to_owned(),
        };
        let header = adw::HeaderBar::builder()
            .title_widget(
                &adw::WindowTitle::builder()
                    .title(&title)
                    .subtitle(format!("In the set {set}"))
                    .build(),
            )
            .build();
        header.pack_end(&save);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&content));
        let dialog = adw::Dialog::builder()
            .child(&view)
            .content_width(480)
            .build();
        let (page, set, closing) = (self.clone(), set.to_owned(), dialog.clone());
        save.connect_clicked(move |_| {
            let named = name.text().trim().to_owned();
            if !is_valid_secret_name(&named) {
                crate::mcp::show(
                    &message,
                    "A secret's name is uppercase letters, digits and underscores, such as API_KEY.",
                    true,
                );
                return;
            }
            // The value leaves the form before the command goes.
            let typed = from_file
                .borrow_mut()
                .take()
                .map_or_else(|| value.text().to_string(), |(_, text)| text);
            value.set_text("");
            let Some(secret) = SecretValue::new(typed) else {
                crate::mcp::show(&message, "Type a value, or add one from a file.", true);
                return;
            };
            page.change(CommandBody::PutSecret {
                set: set.clone(),
                name: named,
                description: description.text().trim().to_owned(),
                value: secret,
                assertion: None,
            });
            closing.close();
        });
        dialog.present(Some(anchor));
    }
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

/// A host's row: its name and top projects, how current the hub's copy is, with Why? when
/// it is behind, and its session count.
fn host_row(host: &Host, now: Timestamp) -> adw::ActionRow {
    let tone = if host.freshness == Freshness::CaughtUp {
        Tone::Success
    } else {
        Tone::Warning
    };
    let mut suffixes: Vec<gtk::Widget> =
        vec![design::status(&host.freshness.label(now), tone).upcast()];
    if let Some(why) = host.freshness.why(&host.name, now) {
        let text = gtk::Label::builder()
            .label(why)
            .wrap(true)
            .max_width_chars(40)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .build();
        let button = gtk::MenuButton::builder()
            .label("Why?")
            .popover(&gtk::Popover::builder().child(&text).build())
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("flat");
        suffixes.push(button.upcast());
    } else if let Some(last) = host.last_batch {
        let when = caption(&ago(last, now));
        when.set_wrap(false);
        when.add_css_class("ds-status");
        suffixes.push(when.upcast());
    }
    let sessions = gtk::Label::new(Some(&host.sessions.to_string()));
    sessions.add_css_class("numeric");
    sessions.add_css_class("ds-status");
    sessions.set_width_chars(3);
    sessions.set_xalign(1.0);
    suffixes.push(sessions.upcast());
    design::data_row(
        &host.name,
        &host.top_projects,
        &design::mark(Some("computer-symbolic"), ""),
        &suffixes,
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freshness_says_how_far_behind_and_why() {
        let now: Timestamp = "2026-12-01T12:00:00Z".parse().expect("a time");
        let since: Timestamp = "2026-12-01T06:00:00Z".parse().expect("a time");
        let offline = Freshness::new(false, since, None);
        assert_eq!(offline.label(now), "6 h behind");
        assert!(
            offline
                .why("work-mbp", now)
                .is_some_and(|why| why.starts_with("work-mbp has not reached the hub for 6 h"))
        );
        assert_eq!(
            Freshness::new(true, since, Some(2_000)),
            Freshness::CaughtUp
        );
        assert_eq!(
            Freshness::new(true, since, Some(600_000)).label(now),
            "10 min behind"
        );
        assert_eq!(set_name_problem("prod"), None);
        assert!(set_name_problem("Prod").is_some());
        assert!(is_valid_secret_name("API_KEY") && !is_valid_secret_name("1KEY"));
    }
}
