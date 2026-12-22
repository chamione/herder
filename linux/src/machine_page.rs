//! A machine's page under its card, section by section as the Mac's: MCP servers, Capacity,
//! Backup, Hub work, Secrets, Public addresses, Connection and herder. Each section is drawn into its
//! own slot and drawn again only when what it shows changed, so a field being typed in keeps
//! its text while round trips come in.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionQuality, ConnectionState, Machine};
use herder_protocol::{
    CommandBody, CommandResult, HostId, HostReplication, HubWorkSettings, LinkedHub,
    MAX_TURNS_LIMIT, Role, SecretSet, Timestamp, UpdateStage, UpdateWhen,
};

use crate::design::{self, DestructiveAction, Kind, Scope, Tone};
use crate::hub::{is_hub, route_name};
use crate::machines::MachineOps;
use crate::mcp::McpServers;
use crate::session_view::Sender;
use crate::{remote, remote_page};

/// Where a machine backs its sessions up, as it answers `get_hub_link`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupLink {
    /// It is a hub, which machines back up to.
    Hub,
    /// It backs up to this hub.
    Linked(LinkedHub),
    /// It backs up nowhere; `local_hub` when a hub is installed on its machine, to claim and
    /// link.
    Nowhere { local_hub: bool },
}

/// What a machine said, or is being asked.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked<T> {
    Asking,
    Answered(T),
    Failed(String),
}

/// A change of a machine's connection, as this device saw it.
#[derive(Clone, Debug, PartialEq)]
struct Change {
    state: ConnectionState,
    at: Timestamp,
}

/// A round trip measured, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Trip {
    ms: u32,
    at: Timestamp,
}

/// The page's sections. Cheap to clone.
#[derive(Clone, Default)]
pub struct Sections {
    state: Rc<RefCell<State>>,
    mcp: McpServers,
}

#[derive(Default)]
struct State {
    sender: Option<Sender>,
    ops: Option<Rc<dyn MachineOps>>,
    /// What **Add hub…** does: Add a machine.
    add_hub: Option<Rc<dyn Fn()>>,
    /// What **Open secrets** does with the hub's host id.
    open_hub: Option<OpenHub>,
    all: Vec<Machine>,
    page: Option<Page>,
    backup: HashMap<HostId, Asked<BackupLink>>,
    /// Whether each machine takes work from its hub, and the most that work may do.
    hub_work: HashMap<HostId, Asked<HubWorkSettings>>,
    /// Each owned hub's secret sets, as last listed.
    sets: HashMap<HostId, Vec<SecretSet>>,
    public: HashMap<HostId, Asked<Vec<String>>>,
    /// The turn limit picked and not yet reported back, and whether one is on its way.
    turns: HashMap<HostId, u32>,
    sending_turns: bool,
    /// Each section's error, by machine and section.
    errors: HashMap<(HostId, &'static str), String>,
    /// A command of the section under way, by machine and section.
    working: HashMap<(HostId, &'static str), bool>,
    log: HashMap<HostId, Vec<Change>>,
    trips: HashMap<HostId, Vec<Trip>>,
    /// The herder updates asked for, with the version the machine ran then.
    updates: HashMap<HostId, Option<String>>,
    /// The address a Connect is switching to, and the address the last failed on, with why.
    connecting: Option<String>,
    connect_failure: Option<(String, String)>,
    /// The tunnel address a browser sign-in to its login proxy is under way for.
    signing_in: Option<String>,
}

/// Opens a hub's page, by its host id.
pub type OpenHub = Rc<dyn Fn(&HostId)>;

/// The open page: its machine and its slots, in order.
struct Page {
    host_id: HostId,
    slots: Vec<Slot>,
    /// The Connection section's rows that stay while the page is open.
    name: adw::EntryRow,
    addresses: adw::ExpanderRow,
}

/// A place on the page a section is drawn in, with what it was drawn from.
#[derive(Clone)]
struct Slot {
    holder: gtk::Box,
    key: Rc<RefCell<Option<String>>>,
}

impl Slot {
    fn new() -> Self {
        Self {
            holder: gtk::Box::new(gtk::Orientation::Vertical, 0),
            key: Rc::default(),
        }
    }

    /// Draws `build`'s widget in the slot unless it was drawn from `key` last.
    fn draw(&self, key: String, build: impl FnOnce() -> Option<gtk::Widget>) {
        if self.key.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.key.borrow_mut() = Some(key);
        while let Some(child) = self.holder.first_child() {
            self.holder.remove(&child);
        }
        if let Some(widget) = build() {
            self.holder.append(&widget);
        }
    }
}

/// The slots, by section.
const MCP: usize = 0;
const CAPACITY: usize = 1;
const BACKUP: usize = 2;
const HUB_WORK: usize = 3;
const SECRETS: usize = 4;
const PUBLIC: usize = 5;
const CONNECTION: usize = 6;
const ADDRESSES: usize = 7;
const HEALTH: usize = 8;
const HERDER: usize = 9;

/// What the Hub work section is about.
const HUB_WORK_CAPTION: &str = "Scheduled jobs and agents’ work your hub sends to this machine.";
/// What the 24/7 switch says it does.
const ALWAYS_ON_HINT: &str = "On around the clock: runs scheduled jobs and personal agents";

impl Sections {
    pub fn set_sender(&self, sender: Sender) {
        self.mcp.set_sender(Rc::clone(&sender));
        let mut state = self.state.borrow_mut();
        state.sender = Some(sender);
        state.backup.clear();
        state.hub_work.clear();
        state.public.clear();
    }

    pub fn set_ops(&self, ops: Rc<dyn MachineOps>) {
        self.state.borrow_mut().ops = Some(ops);
    }

    pub fn set_add_hub(&self, add: Rc<dyn Fn()>) {
        self.state.borrow_mut().add_hub = Some(add);
    }

    pub fn set_open_hub(&self, open: OpenHub) {
        self.state.borrow_mut().open_hub = Some(open);
    }

    /// Takes the machines: keeps each one's connection changes and round trips, and redraws
    /// the open page.
    pub fn show(&self, machines: &[Machine]) {
        let now = Timestamp::now();
        {
            let mut state = self.state.borrow_mut();
            for machine in machines {
                let log = state.log.entry(machine.host_id.clone()).or_default();
                if log.last().map(|c| &c.state) != Some(&machine.connection) {
                    log.push(Change {
                        state: machine.connection.clone(),
                        at: now,
                    });
                }
                if let (ConnectionState::Connected, Some(ms)) =
                    (&machine.connection, machine.quality.last_rtt_ms)
                {
                    let trips = state.trips.entry(machine.host_id.clone()).or_default();
                    if trips.last().map(|t| t.ms) != Some(ms) {
                        trips.push(Trip { ms, at: now });
                        let over = trips.len().saturating_sub(60);
                        trips.drain(..over);
                    }
                }
            }
            state.all = machines.to_vec();
        }
        self.refresh();
    }

    /// The page's sections for `host_id`, asked for what they show.
    pub fn open(&self, host_id: &HostId) -> gtk::Box {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.add_css_class("machine-sections");
        let slots: Vec<Slot> = (0..=HERDER).map(|_| Slot::new()).collect();
        let connection = adw::PreferencesGroup::builder().title("Connection").build();
        // The card heads the group's list, as a row that does nothing.
        let card = adw::PreferencesRow::builder()
            .activatable(false)
            .child(&slots[CONNECTION].holder)
            .build();
        connection.add(&card);
        let name = adw::EntryRow::builder()
            .title("Name on this device")
            .show_apply_button(true)
            .build();
        name.set_tooltip_text(Some("Only this device shows it"));
        connection.add(&name);
        let addresses = adw::ExpanderRow::builder().title("Addresses").build();
        addresses.add_row(&slots[ADDRESSES].holder);
        addresses.add_row(&slots[HEALTH].holder);
        connection.add(&addresses);
        for (index, slot) in slots.iter().enumerate() {
            match index {
                CONNECTION => page.append(&connection),
                ADDRESSES | HEALTH => {}
                _ => page.append(&slot.holder),
            }
        }
        let this = self.clone();
        let renamed = host_id.clone();
        name.connect_apply(move |row| this.rename(&renamed, &row.text()));
        let machine = self
            .state
            .borrow()
            .all
            .iter()
            .find(|m| &m.host_id == host_id)
            .cloned();
        if let Some(machine) = &machine {
            name.set_text(&machine.name);
            let owner = machine.role == Some(Role::Owner);
            let connected = machine.connection == ConnectionState::Connected;
            if owner && connected && !is_hub(machine) {
                self.mcp.reload(host_id);
                self.ask_backup(host_id);
                self.hub_work_command(host_id, CommandBody::GetHubWork);
            }
            if owner && connected {
                self.ask_public(host_id);
            }
        }
        {
            let mut state = self.state.borrow_mut();
            state.connecting = None;
            state.connect_failure = None;
            state.page = Some(Page {
                host_id: host_id.clone(),
                slots,
                name,
                addresses,
            });
        }
        let redraw = self.clone();
        self.mcp.set_changed(Rc::new(move || redraw.refresh()));
        self.refresh();
        page
    }

    /// The page closed.
    pub fn close(&self) {
        self.state.borrow_mut().page = None;
    }

    /// Draws each section of the open page that changed.
    fn refresh(&self) {
        let (machine, all, slots) = {
            let state = self.state.borrow();
            let Some(page) = &state.page else {
                return;
            };
            let Some(machine) = state
                .all
                .iter()
                .find(|m| m.host_id == page.host_id)
                .cloned()
            else {
                return;
            };
            page.addresses.set_subtitle(&glib::markup_escape_text(
                &machine
                    .address
                    .as_ref()
                    .map(|address| {
                        format!("Connected through {}", address_label(address, &state.all))
                    })
                    .unwrap_or_default(),
            ));
            if !page.name.has_focus() && page.name.text() != machine.name {
                page.name.set_text(&machine.name);
            }
            (machine, state.all.clone(), page.slots.clone())
        };
        let runs_sessions = machine.hosts.is_empty() && !is_hub(&machine);
        let owner = machine.role == Some(Role::Owner);
        let connected = machine.connection == ConnectionState::Connected;

        let mcp = self.mcp.load(&machine.host_id);
        slots[MCP].draw(
            format!(
                "{runs_sessions}{:?}{:?}{mcp:?}{:?}",
                machine.role,
                machine.connection,
                mcp_targets(&all)
            ),
            || runs_sessions.then(|| self.mcp.section(&machine, &all).upcast()),
        );

        let pending = self.state.borrow().turns.get(&machine.host_id).copied();
        let turn_error = self.error(&machine.host_id, "turns");
        slots[CAPACITY].draw(
            format!(
                "{runs_sessions}{:?}{owner}{connected}{pending:?}{turn_error:?}",
                machine.resources.as_ref().map(|r| (
                    r.running_turns,
                    r.max_turns,
                    r.waiting_turns,
                    r.cpu_cores,
                    r.memory_total_bytes
                ))
            ),
            || {
                let resources = machine.resources.as_ref().filter(|_| runs_sessions)?;
                Some(
                    self.capacity(&machine, resources, owner && connected)
                        .upcast(),
                )
            },
        );

        let backup = self.state.borrow().backup.get(&machine.host_id).cloned();
        let status = backup_status(&machine, backup.as_ref(), &all);
        let backup_key = format!(
            "{runs_sessions}{owner}{connected}{backup:?}{status}{:?}{:?}{}",
            self.error(&machine.host_id, "backup"),
            self.working(&machine.host_id, "backup"),
            backup_hubs(&machine.host_id, &all)
                .iter()
                .map(|m| m.name.as_str())
                .collect::<String>()
        );
        slots[BACKUP].draw(backup_key, || {
            (runs_sessions && owner && connected).then(|| {
                self.backup(&machine, &all, backup.as_ref(), &status)
                    .upcast()
            })
        });

        let hub_work = self.state.borrow().hub_work.get(&machine.host_id).cloned();
        slots[HUB_WORK].draw(
            format!(
                "{runs_sessions}{owner}{connected}{hub_work:?}{:?}",
                self.error(&machine.host_id, "hub_work")
            ),
            || {
                (runs_sessions && owner && connected)
                    .then(|| self.hub_work(&machine, hub_work.as_ref()).upcast())
            },
        );

        let sets = self.linked_hub(&machine, &all).and_then(|hub| {
            self.state.borrow().sets.get(&hub.host_id).map(|sets| {
                sets.iter()
                    .filter(|set| set.hosts.contains(&machine.host_id))
                    .count()
            })
        });
        let secrets_key = format!(
            "{runs_sessions}{owner}{connected}{:?}{backup:?}{sets:?}{:?}{:?}",
            machine.role,
            self.error(&machine.host_id, "secrets"),
            self.working(&machine.host_id, "secrets"),
        );
        slots[SECRETS].draw(secrets_key, || {
            let shows =
                runs_sessions && ((owner && connected) || machine.role == Some(Role::Member));
            shows.then(|| self.secrets(&machine, &all, backup.as_ref(), sets).upcast())
        });

        let public = self.state.borrow().public.get(&machine.host_id).cloned();
        slots[PUBLIC].draw(
            format!(
                "{owner}{connected}{public:?}{:?}",
                self.error(&machine.host_id, "public")
            ),
            || (owner && connected).then(|| self.public(&machine, public.as_ref()).upcast()),
        );

        let facts =
            ConnectionFacts::new(&machine, &all, self.log(&machine.host_id), Timestamp::now());
        slots[CONNECTION].draw(format!("{facts:?}"), || Some(facts.card().upcast()));

        let (connecting, failure, signing_in) = {
            let state = self.state.borrow();
            (
                state.connecting.clone(),
                state.connect_failure.clone(),
                state.signing_in.clone(),
            )
        };
        slots[ADDRESSES].draw(
            format!(
                "{:?}{:?}{connecting:?}{failure:?}{signing_in:?}{:?}{:?}{:?}",
                machine.addresses,
                machine.address,
                machine.address_headers,
                machine.front_doors,
                self.error(&machine.host_id, "addresses")
            ),
            || Some(self.addresses(&machine, &all).upcast()),
        );

        let trips = self
            .state
            .borrow()
            .trips
            .get(&machine.host_id)
            .cloned()
            .unwrap_or_default();
        let log = self.log(&machine.host_id);
        let now = Timestamp::now();
        let health = Health::new(&log, now);
        slots[HEALTH].draw(
            format!(
                "{:?}{trips:?}{:?}{}",
                machine.quality,
                Health::runs(&log, now),
                health.reconnects
            ),
            || Some(health_view(&machine.quality, &trips, &log, now).upcast()),
        );

        let asked = self.state.borrow().updates.get(&machine.host_id).cloned();
        slots[HERDER].draw(
            format!(
                "{runs_sessions}{owner}{connected}{:?}{:?}{asked:?}{:?}",
                machine.herder_version,
                machine.update,
                machine.resources.as_ref().map(|r| r.running_turns)
            ),
            || (runs_sessions && owner).then(|| self.herder(&machine).upcast()),
        );
    }

    fn log(&self, host_id: &HostId) -> Vec<Change> {
        self.state
            .borrow()
            .log
            .get(host_id)
            .cloned()
            .unwrap_or_default()
    }

    fn error(&self, host_id: &HostId, section: &'static str) -> Option<String> {
        self.state
            .borrow()
            .errors
            .get(&(host_id.clone(), section))
            .cloned()
    }

    fn working(&self, host_id: &HostId, section: &'static str) -> bool {
        self.state
            .borrow()
            .working
            .get(&(host_id.clone(), section))
            .copied()
            .unwrap_or(false)
    }

    fn set_error(&self, host_id: &HostId, section: &'static str, error: Option<String>) {
        let key = (host_id.clone(), section);
        let mut state = self.state.borrow_mut();
        match error {
            Some(error) => state.errors.insert(key, error),
            None => state.errors.remove(&key),
        };
    }

    fn sender(&self) -> Option<Sender> {
        self.state.borrow().sender.clone()
    }

    /// Renames the machine on this device, unless the name is blank or the same.
    fn rename(&self, host_id: &HostId, name: &str) {
        let name = name.trim();
        let ops = self.state.borrow().ops.clone();
        let same = self
            .state
            .borrow()
            .all
            .iter()
            .any(|m| &m.host_id == host_id && m.name == name);
        if let Some(ops) = ops
            && !name.is_empty()
            && !same
            && let Err(err) = ops.rename(host_id.clone(), name.to_owned())
        {
            self.set_error(host_id, "addresses", Some(err));
            self.refresh();
        }
    }

    // MARK: Capacity

    /// The "Turns at once" row of a machine's Capacity: its limit with a stepper for owners,
    /// what fits on the machine and how many turns run and wait now.
    // screen: turn-limit
    fn capacity(
        &self,
        machine: &Machine,
        resources: &herder_protocol::HostResources,
        can_change: bool,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("Capacity").build();
        let pending = self.state.borrow().turns.get(&machine.host_id).copied();
        let value = pending.unwrap_or(resources.max_turns);
        let row = adw::ActionRow::builder()
            .title("Turns at once")
            .subtitle(fit_hint(resources.cpu_cores, resources.memory_total_bytes))
            .tooltip_text(format!(
                "Agent turns this machine runs at the same time; more turns use more CPU and \
                 memory. The rest wait for a free slot. {} running · {} waiting.",
                resources.running_turns, resources.waiting_turns
            ))
            .build();
        row.add_css_class("turn-limit");
        if let Some(error) = self.error(&machine.host_id, "turns") {
            row.set_subtitle(&glib::markup_escape_text(&error));
            row.add_css_class("error");
        } else if pending.is_some() {
            row.set_subtitle("Saving…");
        }
        if resources.waiting_turns > 0 {
            let waiting = gtk::Label::new(Some(&format!("{} waiting", resources.waiting_turns)));
            waiting.add_css_class("warning");
            row.add_suffix(&waiting);
        }
        if can_change {
            let spin = gtk::SpinButton::with_range(1.0, f64::from(MAX_TURNS_LIMIT), 1.0);
            spin.set_value(f64::from(value));
            spin.set_valign(gtk::Align::Center);
            let this = self.clone();
            let host_id = machine.host_id.clone();
            spin.connect_value_changed(move |spin| {
                this.pick_turns(&host_id, spin.value_as_int().max(1) as u32);
            });
            row.add_suffix(&spin);
        } else {
            let label = gtk::Label::new(Some(&value.to_string()));
            label.add_css_class("title-3");
            row.add_suffix(&label);
        }
        group.add(&row);
        group
    }

    /// Applies a new turn limit as soon as it is picked, one command at a time: picks made
    /// while one is in flight collapse into the latest, which is sent next.
    fn pick_turns(&self, host_id: &HostId, value: u32) {
        self.state.borrow_mut().turns.insert(host_id.clone(), value);
        self.set_error(host_id, "turns", None);
        if self.state.borrow().sending_turns {
            return;
        }
        self.flush_turns(host_id.clone(), None);
    }

    fn flush_turns(&self, host_id: HostId, sent: Option<u32>) {
        let Some(sender) = self.sender() else {
            return;
        };
        let pending = self.state.borrow().turns.get(&host_id).copied();
        let Some(value) = pending.filter(|value| Some(*value) != sent) else {
            self.state.borrow_mut().sending_turns = false;
            return;
        };
        self.state.borrow_mut().sending_turns = true;
        let this = self.clone();
        glib::spawn_future_local(async move {
            let reply = sender(
                host_id.clone(),
                CommandBody::SetResourceLimits { max_turns: value },
            )
            .await;
            match reply {
                Ok(_) => this.flush_turns(host_id, Some(value)),
                Err(err) => {
                    let mut state = this.state.borrow_mut();
                    state.sending_turns = false;
                    state.turns.remove(&host_id);
                    state.errors.insert((host_id, "turns"), err);
                    drop(state);
                    this.refresh();
                }
            }
        });
    }

    // MARK: Backup

    /// Asks `host_id` where it backs up; a failure shows only while nothing is known.
    fn ask_backup(&self, host_id: &HostId) {
        let Some(sender) = self.sender() else {
            return;
        };
        self.state
            .borrow_mut()
            .backup
            .entry(host_id.clone())
            .or_insert(Asked::Asking);
        let this = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let answer = match sender(host_id.clone(), CommandBody::GetHubLink).await {
                Ok(CommandResult::HubLink { is_hub: true, .. }) => Asked::Answered(BackupLink::Hub),
                Ok(CommandResult::HubLink { hub, local_hub, .. }) => Asked::Answered(
                    hub.map_or(BackupLink::Nowhere { local_hub }, BackupLink::Linked),
                ),
                Ok(_) => Asked::Failed("the machine did not say where it backs up".to_owned()),
                Err(err) => Asked::Failed(err),
            };
            {
                let mut state = this.state.borrow_mut();
                let known = matches!(state.backup.get(&host_id), Some(Asked::Answered(_)));
                if !(known && matches!(answer, Asked::Failed(_))) {
                    state.backup.insert(host_id.clone(), answer);
                }
            }
            this.list_sets(&host_id);
            this.refresh();
        });
    }

    /// The paired hub a machine's link names, by its fingerprint.
    fn linked_hub(&self, machine: &Machine, all: &[Machine]) -> Option<Machine> {
        let link = self.state.borrow().backup.get(&machine.host_id).cloned();
        let Some(Asked::Answered(BackupLink::Linked(linked))) = link else {
            return None;
        };
        paired_hub(&linked, all)
    }

    /// Lists the secret sets of the hub `host_id` is linked to, when this device owns it.
    fn list_sets(&self, host_id: &HostId) {
        let all = self.state.borrow().all.clone();
        let Some(machine) = all.iter().find(|m| &m.host_id == host_id) else {
            return;
        };
        let Some(hub) = self.linked_hub(machine, &all).filter(|hub| {
            hub.role == Some(Role::Owner) && hub.connection == ConnectionState::Connected
        }) else {
            return;
        };
        let Some(sender) = self.sender() else {
            return;
        };
        let this = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(CommandResult::Secrets { sets, .. }) =
                sender(hub.host_id.clone(), CommandBody::ListSecrets).await
            {
                this.state.borrow_mut().sets.insert(hub.host_id, sets);
                this.refresh();
            }
        });
    }

    /// A machine's Backup section: the hub it is linked to and how far that got, Unlink, and
    /// its Back up switch; or the ways to get a hub to back up to.
    // screen: backup
    fn backup(
        &self,
        machine: &Machine,
        all: &[Machine],
        link: Option<&Asked<BackupLink>>,
        status: &str,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("Backup").build();
        let working = self.working(&machine.host_id, "backup");
        match link {
            None | Some(Asked::Asking) => {
                let row = adw::ActionRow::builder().title("Backup").build();
                row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
                group.add(&row);
            }
            Some(Asked::Failed(_)) => {}
            // A state with nothing to do about it is the group's description, not a row.
            Some(Asked::Answered(BackupLink::Hub)) => {
                group.set_description(Some("Other machines back up to this hub."));
            }
            Some(Asked::Answered(BackupLink::Linked(linked))) => {
                let paired = paired_hub(linked, all);
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(
                        &paired.as_ref().map_or("Linked to a hub".to_owned(), |hub| {
                            format!("Linked to {}", hub.name)
                        }),
                    ))
                    .subtitle(glib::markup_escape_text(status))
                    .build();
                let unlink = design::button("Unlink…", Kind::Danger);
                unlink.set_valign(gtk::Align::Center);
                unlink.set_sensitive(!working);
                let this = self.clone();
                let (host, machine_name, linked_hub, hub_name) = (
                    machine.host_id.clone(),
                    machine.name.clone(),
                    linked.clone(),
                    paired.as_ref().map(|hub| hub.name.clone()),
                );
                unlink.connect_clicked(move |button| {
                    this.confirm_unlink(
                        button,
                        &host,
                        &machine_name,
                        &linked_hub,
                        hub_name.as_deref(),
                    );
                });
                row.add_suffix(&unlink);
                group.add(&row);
                group.add(&self.link_switch(
                    &machine.host_id,
                    linked,
                    true,
                    "Back up sessions",
                    "Copies every session to the hub",
                    working,
                ));
            }
            Some(Asked::Answered(BackupLink::Nowhere { local_hub })) => {
                group.set_description(Some(&format!(
                    "Not backed up: its sessions live only on {}.",
                    machine.name
                )));
                self.hub_choices(&group, machine, all, *local_hub, working);
            }
        }
        self.error_row(&group, &machine.host_id, "backup");
        group
    }

    fn error_row(&self, group: &adw::PreferencesGroup, host_id: &HostId, section: &'static str) {
        if let Some(error) = self.error(host_id, section) {
            let title = if section == "backup" {
                "Couldn’t change the backup"
            } else {
                "Couldn’t link a hub"
            };
            let callout = design::callout(Tone::Danger, title, &error, &[]);
            callout.set_margin_top(8);
            group.add(&callout);
        }
    }

    /// One of a linked machine's switches, Back up or Secrets, set on the machine when
    /// flipped; back as the machine has it if that fails.
    fn link_switch(
        &self,
        host_id: &HostId,
        linked: &LinkedHub,
        backup: bool,
        title: &str,
        subtitle: &str,
        working: bool,
    ) -> adw::SwitchRow {
        let row = adw::SwitchRow::builder()
            .title(title)
            .subtitle(glib::markup_escape_text(subtitle))
            .active(if backup {
                linked.backup
            } else {
                linked.secrets
            })
            .sensitive(!working)
            .build();
        let this = self.clone();
        let (host_id, linked) = (host_id.clone(), linked.clone());
        row.connect_active_notify(move |row| {
            let mut switched = linked.clone();
            if backup {
                switched.backup = row.is_active();
            } else {
                switched.secrets = row.is_active();
            }
            this.state.borrow_mut().backup.insert(
                host_id.clone(),
                Asked::Answered(BackupLink::Linked(switched.clone())),
            );
            let section = if backup { "backup" } else { "secrets" };
            this.run(
                &host_id,
                section,
                vec![(
                    host_id.clone(),
                    CommandBody::SetHubLink {
                        backup: switched.backup,
                        secrets: switched.secrets,
                    },
                )],
            );
        });
        row
    }

    /// Asks before unlinking the machine from its hub, naming both and what stops, then
    /// unlinks it and unpairs it from the hub when this device owns that hub.
    fn confirm_unlink(
        &self,
        anchor: &gtk::Button,
        host_id: &HostId,
        name: &str,
        linked: &LinkedHub,
        hub: Option<&str>,
    ) {
        let this = self.clone();
        let (host_id, linked_hub) = (host_id.clone(), linked.clone());
        design::confirm_destructive(anchor, &unlinking(name, linked, hub), move || {
            let all = this.state.borrow().all.clone();
            let mut commands = vec![(host_id.clone(), CommandBody::UnlinkHub)];
            if let Some(hub) =
                paired_hub(&linked_hub, &all).filter(|hub| hub.role == Some(Role::Owner))
            {
                commands.push((
                    hub.host_id,
                    CommandBody::RevokeHubHost {
                        host_id: host_id.clone(),
                    },
                ));
            }
            this.run(&host_id, "backup", commands);
        });
    }

    /// Sends `commands` in turn for a section of `host_id`'s page, then asks again where it
    /// backs up; the first refusal shows in the section.
    fn run(&self, host_id: &HostId, section: &'static str, commands: Vec<(HostId, CommandBody)>) {
        let Some(sender) = self.sender() else {
            return;
        };
        self.state
            .borrow_mut()
            .working
            .insert((host_id.clone(), section), true);
        self.set_error(host_id, section, None);
        self.refresh();
        let this = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let mut failed = None;
            for (to, command) in commands {
                if let Err(err) = sender(to, command).await {
                    failed = Some(err);
                    break;
                }
            }
            this.state
                .borrow_mut()
                .working
                .remove(&(host_id.clone(), section));
            this.set_error(&host_id, section, failed);
            this.ask_backup(&host_id);
            this.refresh();
        });
    }

    /// Links `machine` to `hub` for backup and secrets: a host-only code from the hub, named
    /// after the machine, handed to the machine with the hub's addresses.
    fn link(&self, machine: &Machine, hub: &Machine) {
        let section = "backup";
        let Some(sender) = self.sender() else {
            return;
        };
        let key = (machine.host_id.clone(), section);
        self.state.borrow_mut().working.insert(key.clone(), true);
        self.set_error(&machine.host_id, section, None);
        self.refresh();
        let this = self.clone();
        let (machine, hub) = (machine.clone(), hub.clone());
        glib::spawn_future_local(async move {
            let name: String = machine
                .name
                .trim()
                .chars()
                .take(MAX_HUB_HOST_NAME)
                .collect();
            let result = async {
                let code = match sender(
                    hub.host_id.clone(),
                    CommandBody::PairHubHost { host_name: name },
                )
                .await?
                {
                    CommandResult::HostPairing { code, .. } => code,
                    _ => return Err("the hub did not mint a code".to_owned()),
                };
                sender(
                    machine.host_id.clone(),
                    CommandBody::LinkHub {
                        addresses: hub.addresses.clone(),
                        fingerprint: hub.fingerprint.clone(),
                        pairing_code: code,
                        backup: true,
                        secrets: true,
                    },
                )
                .await
                .map(|_| ())
            }
            .await;
            this.state.borrow_mut().working.remove(&key);
            this.set_error(&machine.host_id, section, result.err());
            this.ask_backup(&machine.host_id);
            this.refresh();
        });
    }

    /// The ways to give a machine linked to no hub one: each connected hub this device owns,
    /// linked to by Back up here, adding a hub you have, and running one on the machine with
    /// `herder hub install`. The first hub you own is the primary action.
    fn hub_choices(
        &self,
        group: &adw::PreferencesGroup,
        machine: &Machine,
        all: &[Machine],
        local_hub: bool,
        working: bool,
    ) {
        let hubs = backup_hubs(&machine.host_id, all);
        for (index, hub) in hubs.iter().enumerate() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&hub.name))
                .subtitle("A hub you own")
                .build();
            let kind = if index == 0 {
                Kind::Primary
            } else {
                Kind::Secondary
            };
            let button = design::button("Back up here", kind);
            button.set_valign(gtk::Align::Center);
            button.set_sensitive(!working);
            let this = self.clone();
            let (machine, hub) = (machine.clone(), hub.clone());
            button.connect_clicked(move |_| this.link(&machine, &hub));
            row.add_suffix(&button);
            group.add(&row);
        }
        if hubs.is_empty() {
            group.add(&self.add_hub_row("Use a hub you have", "Add it to your fleet as its owner"));
        }
        if local_hub {
            group.add(&self.add_hub_row(
                &format!("A hub is installed on {}", machine.name),
                "Run herder claim there to own it, then add it",
            ));
        } else {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&format!(
                    "Run a hub on {}",
                    machine.name
                )))
                .subtitle(format!(
                    "Run {INSTALL_HUB} there, then add the hub with the link it prints"
                ))
                .build();
            let copy = design::icon_button("edit-copy-symbolic", &format!("Copy {INSTALL_HUB}"));
            copy.set_valign(gtk::Align::Center);
            copy.connect_clicked(|button| button.clipboard().set_text(INSTALL_HUB));
            row.add_suffix(&copy);
            group.add(&row);
        }
    }

    fn add_hub_row(&self, title: &str, subtitle: &str) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(title))
            .subtitle(glib::markup_escape_text(subtitle))
            .build();
        let button = design::button("Add hub…", Kind::Secondary);
        button.set_valign(gtk::Align::Center);
        let this = self.clone();
        button.connect_clicked(move |_| {
            let add = this.state.borrow().add_hub.clone();
            if let Some(add) = add {
                add();
            }
        });
        row.add_suffix(&button);
        row
    }

    // MARK: Secrets

    /// A machine's Secrets section: the hub it fetches secrets from, with the sets granted
    /// to it and the way to that hub's secrets, and the switch; or, with no hub, that Backup
    /// links one. Members see only that its owners keep this.
    // screen: machine-secrets
    fn secrets(
        &self,
        machine: &Machine,
        all: &[Machine],
        link: Option<&Asked<BackupLink>>,
        sets: Option<usize>,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("Secrets").build();
        if machine.role != Some(Role::Owner) {
            group.add(
                &adw::ActionRow::builder()
                    .title("Only its owners manage its secrets")
                    .build(),
            );
            return group;
        }
        let working = self.working(&machine.host_id, "secrets");
        let open = |hub: &HostId| {
            let button = design::button("Open secrets", Kind::Secondary);
            button.set_valign(gtk::Align::Center);
            let this = self.clone();
            let hub = hub.clone();
            button.connect_clicked(move |_| {
                let open = this.state.borrow().open_hub.clone();
                if let Some(open) = open {
                    open(&hub);
                }
            });
            button
        };
        match link {
            None | Some(Asked::Asking) => {
                let row = adw::ActionRow::builder().title("Secrets").build();
                row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
                group.add(&row);
            }
            Some(Asked::Failed(_)) => {}
            Some(Asked::Answered(BackupLink::Hub)) => {
                let row = adw::ActionRow::builder()
                    .title("Kept on this hub")
                    .subtitle("In sets you choose machines for")
                    .build();
                row.add_suffix(&open(&machine.host_id));
                group.add(&row);
            }
            Some(Asked::Answered(BackupLink::Linked(linked))) => {
                let paired = paired_hub(linked, all);
                let name = paired
                    .as_ref()
                    .map_or("its hub".to_owned(), |hub| hub.name.clone());
                let owned = paired.as_ref().filter(|hub| {
                    hub.role == Some(Role::Owner) && hub.connection == ConnectionState::Connected
                });
                group.add(&self.link_switch(
                    &machine.host_id,
                    linked,
                    false,
                    &glib::markup_escape_text(&format!("Fetch secrets from {name}")),
                    match owned {
                        _ if !linked.secrets => "Off: sessions here get none",
                        None => "That hub isn’t on this device as yours",
                        Some(_) => "Sessions here get the sets it gives this machine",
                    },
                    working,
                ));
                if let Some(hub) = owned.filter(|_| linked.secrets) {
                    let granted = granted(sets);
                    let row = adw::ActionRow::builder()
                        .title(if granted.is_empty() {
                            "Sets for this machine".to_owned()
                        } else {
                            granted
                        })
                        .build();
                    row.add_suffix(&open(&hub.host_id));
                    group.add(&row);
                }
            }
            // The hubs to link are Backup's, offered once there; linked, the switch shows here.
            Some(Asked::Answered(BackupLink::Nowhere { .. })) => {
                group.set_description(Some(
                    "No hub yet. Secrets come from the hub it backs up to, set under Backup.",
                ));
            }
        }
        self.error_row(&group, &machine.host_id, "secrets");
        group
    }

    // MARK: Hub work

    /// Sends `command`, `get_hub_work` or `set_hub_work`, to `host_id` and shows what it
    /// answers. A change shows at once, and goes back to what the machine has if it fails.
    fn hub_work_command(&self, host_id: &HostId, command: CommandBody) {
        let Some(sender) = self.sender() else {
            return;
        };
        {
            let mut state = self.state.borrow_mut();
            match &command {
                CommandBody::SetHubWork { settings } => {
                    state
                        .hub_work
                        .insert(host_id.clone(), Asked::Answered(*settings));
                }
                _ => {
                    state
                        .hub_work
                        .entry(host_id.clone())
                        .or_insert(Asked::Asking);
                }
            }
        }
        let this = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let changing = matches!(command, CommandBody::SetHubWork { .. });
            let answer = match sender(host_id.clone(), command).await {
                Ok(CommandResult::HubWork { settings }) => Ok(settings),
                Ok(_) => Err("the machine did not say how it takes hub work".to_owned()),
                Err(err) => Err(err),
            };
            match answer {
                Ok(settings) => {
                    this.state
                        .borrow_mut()
                        .hub_work
                        .insert(host_id.clone(), Asked::Answered(settings));
                    this.set_error(&host_id, "hub_work", None);
                }
                Err(err) if changing => {
                    this.set_error(&host_id, "hub_work", Some(err));
                    this.hub_work_command(&host_id, CommandBody::GetHubWork);
                }
                Err(err) => {
                    let mut state = this.state.borrow_mut();
                    if !matches!(state.hub_work.get(&host_id), Some(Asked::Answered(_))) {
                        state.hub_work.insert(host_id.clone(), Asked::Failed(err));
                    }
                }
            }
            this.refresh();
        });
    }

    /// A machine's Hub work, for its owners: its 24/7 mark, whether its hub runs scheduled
    /// jobs and personal agents on it, and the most that work may do there, each set on the
    /// machine when changed.
    // screen: machine-hub-work
    fn hub_work(
        &self,
        machine: &Machine,
        asked: Option<&Asked<HubWorkSettings>>,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("Hub work")
            .description(HUB_WORK_CAPTION)
            .build();
        match asked {
            None | Some(Asked::Asking) => {
                let row = adw::ActionRow::builder().title("24/7").build();
                row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
                group.add(&row);
            }
            Some(Asked::Failed(err)) => {
                group.add(&design::callout(
                    Tone::Danger,
                    "Couldn’t read the hub work",
                    err,
                    &[],
                ));
            }
            Some(Asked::Answered(settings)) => {
                let settings = *settings;
                let always_on = adw::SwitchRow::builder()
                    .title("24/7")
                    .subtitle(ALWAYS_ON_HINT)
                    .active(settings.always_on)
                    .build();
                let this = self.clone();
                let host_id = machine.host_id.clone();
                always_on.connect_active_notify(move |row| {
                    let settings = HubWorkSettings {
                        always_on: row.is_active(),
                        ..settings
                    };
                    this.hub_work_command(&host_id, CommandBody::SetHubWork { settings });
                });
                group.add(&always_on);
                let modes = crate::project_settings::MODES;
                let labels: Vec<&str> = modes
                    .iter()
                    .map(|m| crate::project_settings::mode_label(*m))
                    .collect();
                let permission = adw::ComboRow::builder()
                    .title("Highest permission for hub work")
                    .subtitle("Hub work never runs with more")
                    .model(&gtk::StringList::new(&labels))
                    .build();
                let at = modes
                    .iter()
                    .position(|m| *m == settings.max_permission)
                    .unwrap_or(modes.len() - 1);
                permission.set_selected(u32::try_from(at).unwrap_or(0));
                let this = self.clone();
                let host_id = machine.host_id.clone();
                permission.connect_selected_notify(move |row| {
                    let Some(mode) = usize::try_from(row.selected())
                        .ok()
                        .and_then(|at| modes.get(at).copied())
                    else {
                        return;
                    };
                    let settings = HubWorkSettings {
                        max_permission: mode,
                        ..settings
                    };
                    this.hub_work_command(&host_id, CommandBody::SetHubWork { settings });
                });
                group.add(&permission);
            }
        }
        if let Some(error) = self.error(&machine.host_id, "hub_work") {
            let callout =
                design::callout(Tone::Danger, "Couldn’t change the hub work", &error, &[]);
            callout.set_margin_top(8);
            group.add(&callout);
        }
        group
    }

    // MARK: Public addresses

    fn ask_public(&self, host_id: &HostId) {
        self.settings_addresses(host_id, None);
    }

    /// Reads the machine's public addresses, or saves `wanted` as them, keeping its other
    /// settings; the machine normalizes each and refuses what no other device could reach.
    fn settings_addresses(&self, host_id: &HostId, wanted: Option<Vec<String>>) {
        let Some(sender) = self.sender() else {
            return;
        };
        if !matches!(
            self.state.borrow().public.get(host_id),
            Some(Asked::Answered(_))
        ) {
            self.state
                .borrow_mut()
                .public
                .insert(host_id.clone(), Asked::Asking);
        }
        let this = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let result = async {
                let settings = match sender(host_id.clone(), CommandBody::GetSettings).await? {
                    CommandResult::Settings { settings, .. } => settings,
                    _ => return Err("the machine did not send its settings".to_owned()),
                };
                let Some(wanted) = wanted else {
                    return Ok(settings.public_addresses);
                };
                let mut settings = *settings;
                settings.public_addresses = wanted;
                match sender(
                    host_id.clone(),
                    CommandBody::SetSettings {
                        settings: Box::new(settings),
                    },
                )
                .await?
                {
                    CommandResult::Settings { settings, .. } => Ok(settings.public_addresses),
                    _ => Err("the machine did not send its settings".to_owned()),
                }
            }
            .await;
            match result {
                Ok(addresses) => {
                    this.state
                        .borrow_mut()
                        .public
                        .insert(host_id.clone(), Asked::Answered(addresses));
                    this.set_error(&host_id, "public", None);
                }
                Err(err) => {
                    let mut state = this.state.borrow_mut();
                    if matches!(state.public.get(&host_id), Some(Asked::Asking)) {
                        state
                            .public
                            .insert(host_id.clone(), Asked::Failed(err.clone()));
                    }
                    drop(state);
                    this.set_error(&host_id, "public", Some(err));
                }
            }
            this.refresh();
        });
    }

    /// Where other devices reach a machine from outside its networks: the public addresses
    /// its owner sets here once.
    // screen: public-addresses
    fn public(
        &self,
        machine: &Machine,
        public: Option<&Asked<Vec<String>>>,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("Public addresses")
            .description(PUBLIC_CAPTION)
            .build();
        let error = self.error(&machine.host_id, "public");
        match public {
            Some(Asked::Answered(addresses)) => {
                if addresses.is_empty() {
                    group.add(
                        &adw::ActionRow::builder()
                            .title("None yet: reached only on its own networks, or through a hub")
                            .css_classes(["dim-label"])
                            .build(),
                    );
                }
                for address in addresses {
                    let row = adw::ActionRow::builder()
                        .title(glib::markup_escape_text(address))
                        .build();
                    row.add_css_class("mono");
                    let removal = DestructiveAction {
                        verb: "Remove".to_owned(),
                        object: "public address".to_owned(),
                        identity: address.clone(),
                        detail: String::new(),
                        scope: Scope::Machine(machine.name.clone()),
                        preposition: "from".to_owned(),
                        consequences: vec![
                            "Devices outside its networks stop dialling it there when they next \
                             connect."
                                .to_owned(),
                        ],
                        recovery: Some("Add it again here.".to_owned()),
                        irreversible: None,
                    };
                    let this = self.clone();
                    let host_id = machine.host_id.clone();
                    let kept: Vec<String> = addresses
                        .iter()
                        .filter(|a| *a != address)
                        .cloned()
                        .collect();
                    row.add_suffix(&remote_page::removal_menu(
                        &format!("Remove from {}…", machine.name),
                        &removal,
                        move || this.settings_addresses(&host_id, Some(kept.clone())),
                    ));
                    group.add(&row);
                }
                let entry = adw::EntryRow::builder()
                    .title("Add an address, as host:port or https://host")
                    .use_markup(false)
                    .build();
                let add = design::button("Add", Kind::Secondary);
                add.set_sensitive(false);
                {
                    let add = add.clone();
                    entry.connect_changed(move |entry| {
                        add.set_sensitive(!entry.text().trim().is_empty());
                    });
                }
                let adding = {
                    let (this, host_id, addresses, entry) = (
                        self.clone(),
                        machine.host_id.clone(),
                        addresses.clone(),
                        entry.clone(),
                    );
                    move || {
                        let typed = entry.text().trim().to_owned();
                        if typed.is_empty() {
                            return;
                        }
                        let mut wanted = addresses.clone();
                        wanted.push(typed);
                        this.settings_addresses(&host_id, Some(wanted));
                    }
                };
                let adding = Rc::new(adding);
                {
                    let adding = Rc::clone(&adding);
                    entry.connect_entry_activated(move |_| adding());
                }
                add.connect_clicked(move |_| adding());
                entry.add_suffix(&add);
                group.add(&entry);
                if let Some(error) = error {
                    group.add(&design::callout(Tone::Danger, &error, "", &[]));
                }
            }
            Some(Asked::Failed(why)) => {
                let again = design::button("Try again", Kind::Secondary);
                let this = self.clone();
                let host_id = machine.host_id.clone();
                again.connect_clicked(move |_| this.settings_addresses(&host_id, None));
                group.add(&design::callout(
                    Tone::Warning,
                    &format!("Couldn’t read {}’s public addresses", machine.name),
                    why,
                    &[again],
                ));
            }
            Some(Asked::Asking) | None => {
                let row = adw::ActionRow::builder()
                    .title("Reading its addresses…")
                    .build();
                row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
                group.add(&row);
            }
        }
        group
    }

    // MARK: Connection

    /// The machine's addresses in order, each movable, removable and one to connect through
    /// now, and a field to add one.
    fn addresses(&self, machine: &Machine, all: &[Machine]) -> gtk::Box {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.add_css_class("addresses");
        let caption = gtk::Label::builder()
            .label(
                "Tried first to last: each gets a head start over the ones below it, so the \
                 first that answers wins. Connect moves an address to the top and reconnects \
                 through it now. The port defaults to 7447.",
            )
            .xalign(0.0)
            .wrap(true)
            .build();
        caption.add_css_class("dim-label");
        caption.add_css_class("caption");
        content.append(&caption);
        let (connecting, failure) = {
            let state = self.state.borrow();
            (state.connecting.clone(), state.connect_failure.clone())
        };
        let addresses = machine.addresses.clone();
        for (index, address) in addresses.iter().enumerate() {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let number = gtk::Label::new(Some(&(index + 1).to_string()));
            number.add_css_class("dim-label");
            line.append(&number);
            let label = gtk::Label::builder()
                .label(address_label(address, all))
                .xalign(0.0)
                .selectable(true)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build();
            label.add_css_class("mono");
            line.append(&label);
            if machine.address.as_ref() == Some(address)
                && machine.connection == ConnectionState::Connected
            {
                let in_use = gtk::Label::new(Some("In use"));
                in_use.add_css_class("success");
                line.append(&in_use);
            } else if connecting.as_ref() == Some(address) {
                line.append(&gtk::Spinner::builder().spinning(true).build());
                let label = gtk::Label::new(Some("Connecting…"));
                label.add_css_class("dim-label");
                line.append(&label);
            } else {
                let connect = gtk::Button::builder()
                    .label("Connect")
                    .tooltip_text("Move to the top and reconnect through this address now")
                    .sensitive(connecting.is_none())
                    .build();
                connect.add_css_class("pill-small");
                let this = self.clone();
                let (host_id, address) = (machine.host_id.clone(), address.clone());
                connect.connect_clicked(move |_| this.connect_through(&host_id, &address));
                line.append(&connect);
            }
            line.append(&gtk::Box::builder().hexpand(true).build());
            for (icon, tooltip, to) in [
                ("go-up-symbolic", "Move up", index.checked_sub(1)),
                (
                    "go-down-symbolic",
                    "Move down",
                    (index + 1 < addresses.len()).then_some(index + 1),
                ),
            ] {
                let button = gtk::Button::builder()
                    .icon_name(icon)
                    .tooltip_text(tooltip)
                    .sensitive(to.is_some())
                    .build();
                button.add_css_class("flat");
                let this = self.clone();
                let host_id = machine.host_id.clone();
                let addresses = addresses.clone();
                button.connect_clicked(move |_| {
                    if let Some(to) = to {
                        let mut moved = addresses.clone();
                        moved.swap(index, to);
                        this.set_addresses(&host_id, moved);
                    }
                });
                line.append(&button);
            }
            let remove = gtk::Button::builder()
                .icon_name("list-remove-symbolic")
                .tooltip_text("Remove")
                .sensitive(addresses.len() > 1)
                .build();
            remove.add_css_class("flat");
            let this = self.clone();
            let host_id = machine.host_id.clone();
            let kept: Vec<String> = addresses
                .iter()
                .filter(|a| *a != address)
                .cloned()
                .collect();
            remove.connect_clicked(move |_| this.set_addresses(&host_id, kept.clone()));
            line.append(&remove);
            content.append(&line);
            if remote::takes_headers(address) {
                content.append(&self.tunnel_lines(machine, address));
            }
            if let Some((failed, message)) = &failure
                && failed == address
            {
                let why = gtk::Label::builder()
                    .label(message)
                    .xalign(0.0)
                    .wrap(true)
                    .margin_start(17)
                    .build();
                why.add_css_class("error");
                why.add_css_class("caption");
                content.append(&why);
            }
        }
        let add = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let entry = gtk::Entry::builder()
            .placeholder_text("Host or IP, e.g. box.tailnet.ts.net")
            .hexpand(true)
            .build();
        entry.add_css_class("mono");
        let button = gtk::Button::builder().label("Add").sensitive(false).build();
        {
            let button = button.clone();
            entry.connect_changed(move |entry| {
                button.set_sensitive(!entry.text().trim().is_empty())
            });
        }
        let this = self.clone();
        let host_id = machine.host_id.clone();
        let adding = entry.clone();
        button.connect_clicked(move |_| {
            let typed = adding.text().trim().to_owned();
            let mut wanted = addresses.clone();
            wanted.push(typed);
            this.set_addresses(&host_id, wanted);
        });
        add.append(&entry);
        add.append(&button);
        content.append(&add);
        if let Some(error) = self.error(&machine.host_id, "addresses") {
            let label = gtk::Label::builder()
                .label(error)
                .xalign(0.0)
                .wrap(true)
                .build();
            label.add_css_class("error");
            content.append(&label);
        }
        content
    }

    /// Under a tunnel's address: the headers it sends a proxy in front of it, and the
    /// login proxy's browser sign-in.
    fn tunnel_lines(&self, machine: &Machine, address: &str) -> gtk::Box {
        let lines = gtk::Box::new(gtk::Orientation::Vertical, 2);
        lines.set_margin_start(17);
        let names = machine
            .address_headers
            .get(address)
            .cloned()
            .unwrap_or_default();
        let headers = gtk::Button::builder()
            .label(remote::headers_summary(&names).unwrap_or_else(|| "Proxy headers…".to_owned()))
            .tooltip_text(
                "Headers a proxy in front of this tunnel wants, such as a Cloudflare Access \
                 service token",
            )
            .halign(gtk::Align::Start)
            .build();
        headers.add_css_class("link-small");
        let this = self.clone();
        let (host_id, wanted) = (machine.host_id.clone(), address.to_owned());
        headers.connect_clicked(move |button| {
            if let Some(ops) = this.state.borrow().ops.clone() {
                remote_page::address_headers(button, ops, &host_id, &wanted, &names);
            }
        });
        lines.append(&headers);
        let Some(door) = machine.front_doors.iter().find(|d| d.address == address) else {
            return lines;
        };
        let signing_in = self.state.borrow().signing_in.as_deref() == Some(address);
        let said = |text: &str| {
            let label = gtk::Label::builder().label(text).xalign(0.0).build();
            label.add_css_class("caption");
            label.add_css_class("dim-label");
            label
        };
        if signing_in {
            lines.append(&said("Waiting for you to sign in in the browser…"));
        } else if door.sign_in {
            let sign_in = gtk::Button::builder()
                .label(if door.expires_at.is_none() {
                    "Sign in…"
                } else {
                    "Sign in again…"
                })
                .tooltip_text(
                    "Sign in to the login proxy in front of this tunnel, such as Cloudflare Access",
                )
                .halign(gtk::Align::Start)
                .build();
            sign_in.add_css_class("link-small");
            sign_in.add_css_class("accent");
            let this = self.clone();
            let (host_id, wanted) = (machine.host_id.clone(), address.to_owned());
            sign_in.connect_clicked(move |button| this.sign_in(button, &host_id, &wanted));
            lines.append(&sign_in);
        } else {
            lines.append(&said("Signed in to its login proxy"));
        }
        lines
    }

    /// Signs in with a browser to the login proxy in front of `address`.
    fn sign_in(&self, anchor: &gtk::Button, host_id: &HostId, address: &str) {
        let Some(ops) = self.state.borrow().ops.clone() else {
            return;
        };
        {
            let mut state = self.state.borrow_mut();
            state.signing_in = Some(address.to_owned());
            state.connect_failure = None;
        }
        self.refresh();
        let window = anchor.root().and_downcast::<gtk::Window>();
        let this = self.clone();
        let wanted = address.to_owned();
        ops.front_door_sign_in(
            host_id.clone(),
            address.to_owned(),
            Box::new(move |url| {
                gtk::UriLauncher::new(&url).launch(
                    window.as_ref(),
                    gtk::gio::Cancellable::NONE,
                    |_| {},
                );
            }),
            Box::new(move |result| {
                {
                    let mut state = this.state.borrow_mut();
                    state.signing_in = None;
                    state.connect_failure = result.err().map(|err| (wanted, err));
                }
                this.refresh();
            }),
        );
    }

    fn set_addresses(&self, host_id: &HostId, addresses: Vec<String>) {
        let ops = self.state.borrow().ops.clone();
        if let Some(ops) = ops {
            let result = ops.set_addresses(host_id.clone(), addresses);
            self.set_error(host_id, "addresses", result.err());
            self.refresh();
        }
    }

    /// Puts `address` first and reconnects through it now; says so when another answered.
    fn connect_through(&self, host_id: &HostId, address: &str) {
        let Some(ops) = self.state.borrow().ops.clone() else {
            return;
        };
        {
            let mut state = self.state.borrow_mut();
            state.connecting = Some(address.to_owned());
            state.connect_failure = None;
        }
        self.refresh();
        let this = self.clone();
        let wanted = address.to_owned();
        ops.connect_through(
            host_id.clone(),
            address.to_owned(),
            Box::new(move |result| {
                {
                    let mut state = this.state.borrow_mut();
                    state.connecting = None;
                    state.connect_failure = result.err().map(|err| (wanted, err));
                }
                this.refresh();
            }),
        );
    }

    // MARK: herder

    /// The herder the machine runs, and its Update.
    fn herder(&self, machine: &Machine) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("herder").build();
        let row = adw::ActionRow::builder()
            .title("Version")
            .subtitle(glib::markup_escape_text(
                machine
                    .herder_version
                    .as_deref()
                    .unwrap_or("Too old to say"),
            ))
            .build();
        row.add_suffix(&self.update_button(machine));
        if let Some(stage) = self.update_stage(machine) {
            row.set_subtitle(&glib::markup_escape_text(&stage));
        }
        group.add(&row);
        group
    }

    /// Where a herder update asked from here stands, while it is under way or once it ended.
    fn update_stage(&self, machine: &Machine) -> Option<String> {
        let asked = self.state.borrow().updates.get(&machine.host_id).cloned()?;
        Some(match &machine.update {
            None if machine.herder_version != asked => format!(
                "Updated to {}",
                machine.herder_version.as_deref().unwrap_or("the latest")
            ),
            None => "Starting the update…".to_owned(),
            Some(UpdateStage::WaitingForIdle { running_turns }) => match running_turns {
                1 => "Waiting for 1 turn to end".to_owned(),
                n => format!("Waiting for {n} turns to end"),
            },
            Some(UpdateStage::Downloading { to, .. }) => format!("Downloading {to}…"),
            Some(UpdateStage::Restarting { to, .. }) => format!("Restarting onto {to}…"),
            Some(UpdateStage::UpToDate { version }) => format!("Up to date: {version}"),
            Some(UpdateStage::Failed { reason }) => format!("Update failed: {reason}"),
        })
    }

    /// Updates a machine's herder; with turns running it asks first: when idle, the
    /// default, or now, which ends them. A machine too old to update from here gets the
    /// command to run there once.
    // screen: herder-update
    pub fn update_button(&self, machine: &Machine) -> gtk::Widget {
        if machine.herder_version.is_none() {
            let copy = crate::design::button("herder update", crate::design::Kind::Secondary);
            copy.set_tooltip_text(Some(&format!(
                "Run it on {} to update herder there. Update once by hand; after that it \
                 updates from here.",
                machine.name
            )));
            copy.set_valign(gtk::Align::Center);
            copy.add_css_class("monospace");
            copy.connect_clicked(|button| button.clipboard().set_text("herder update"));
            return copy.upcast();
        }
        let underway = self.state.borrow().updates.contains_key(&machine.host_id)
            && !matches!(
                machine.update,
                Some(UpdateStage::UpToDate { .. } | UpdateStage::Failed { .. })
            )
            && !(machine.update.is_none()
                && self.state.borrow().updates.get(&machine.host_id)
                    != Some(&machine.herder_version));
        let button = crate::design::button(
            if underway { "Updating…" } else { "Update" },
            crate::design::Kind::Secondary,
        );
        button.set_tooltip_text(Some(&format!(
            "Update herder on {} to the latest release and restart it",
            machine.name
        )));
        button.set_valign(gtk::Align::Center);
        button.set_sensitive(
            !underway
                && machine.role == Some(Role::Owner)
                && machine.connection == ConnectionState::Connected,
        );
        let this = self.clone();
        let (host_id, name, version) = (
            machine.host_id.clone(),
            machine.name.clone(),
            machine.herder_version.clone(),
        );
        let running = machine.resources.as_ref().map_or(0, |r| r.running_turns);
        button.connect_clicked(move |button| {
            if running == 0 {
                this.update(&host_id, version.clone(), UpdateWhen::Idle);
                return;
            }
            let dialog = adw::AlertDialog::builder()
                .heading(if running == 1 {
                    format!("A turn is running on {name}")
                } else {
                    format!("{running} turns are running on {name}")
                })
                .body(format!(
                    "Updating restarts herder on {name}. Now ends {}; when idle waits for them \
                     to finish and starts no new turn meanwhile.",
                    if running == 1 {
                        "the running turn".to_owned()
                    } else {
                        format!("the {running} running turns")
                    }
                ))
                .default_response("idle")
                .close_response("cancel")
                .build();
            dialog.add_responses(&[
                ("cancel", "Cancel"),
                (
                    "now",
                    if running == 1 {
                        "Update now and end it"
                    } else {
                        "Update now and end them"
                    },
                ),
                ("idle", "Update when idle"),
            ]);
            dialog.set_response_appearance("now", adw::ResponseAppearance::Destructive);
            dialog.set_response_appearance("idle", adw::ResponseAppearance::Suggested);
            let (this, host_id, version) = (this.clone(), host_id.clone(), version.clone());
            dialog.connect_response(None, move |_, response| match response {
                "idle" => this.update(&host_id, version.clone(), UpdateWhen::Idle),
                "now" => this.update(&host_id, version.clone(), UpdateWhen::Now),
                _ => {}
            });
            dialog.present(Some(button));
        });
        button.upcast()
    }

    fn update(&self, host_id: &HostId, version: Option<String>, when: UpdateWhen) {
        let Some(sender) = self.sender() else {
            return;
        };
        self.state
            .borrow_mut()
            .updates
            .insert(host_id.clone(), version);
        self.refresh();
        let this = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            if let Err(err) = sender(host_id.clone(), CommandBody::UpdateDaemon { when }).await {
                this.state.borrow_mut().updates.remove(&host_id);
                this.set_error(&host_id, "herder", Some(err));
            }
            this.refresh();
        });
    }
}

/// Longest host name a hub takes as a user name.
const MAX_HUB_HOST_NAME: usize = 64;

/// What runs a hub on a machine whose herder cannot install one from here.
const INSTALL_HUB: &str = "herder hub install";

const PUBLIC_CAPTION: &str = "A port forward or TCP proxy to port 7447, or a VPN address, as \
    host:port; or a tunnel that unwraps HTTPS, such as a Cloudflare Tunnel, as its https:// \
    address. Every device picks these up when it next connects.";

/// The machines whose MCP servers this device can change, for the copy menu.
fn mcp_targets(all: &[Machine]) -> Vec<&HostId> {
    all.iter()
        .filter(|m| {
            m.hosts.is_empty()
                && m.role == Some(Role::Owner)
                && m.connection == ConnectionState::Connected
        })
        .map(|m| &m.host_id)
        .collect()
}

/// The paired hub `link` names, by its fingerprint.
/// Unlinking the machine `name` from its hub (`hub`, its name when it is on this device): it
/// stops backing up there and fetching secrets from it; what the hub holds stays.
pub(crate) fn unlinking(name: &str, linked: &LinkedHub, hub: Option<&str>) -> DestructiveAction {
    let hub = hub.unwrap_or("its hub");
    let mut consequences = Vec::new();
    if linked.backup {
        consequences.push(format!("{name} stops backing up its sessions to {hub}."));
    }
    if linked.secrets {
        consequences.push(format!(
            "Sessions on {name} stop getting secrets from {hub}."
        ));
    }
    DestructiveAction {
        verb: "Unlink".to_owned(),
        object: "hub".to_owned(),
        identity: hub.to_owned(),
        detail: String::new(),
        scope: Scope::Machine(name.to_owned()),
        preposition: "from".to_owned(),
        consequences,
        recovery: Some(format!(
            "Link it again here. What {hub} already holds stays there."
        )),
        irreversible: None,
    }
}

fn paired_hub(link: &LinkedHub, all: &[Machine]) -> Option<Machine> {
    all.iter()
        .find(|m| m.fingerprint.eq_ignore_ascii_case(&link.fingerprint))
        .cloned()
}

/// The paired hubs `host_id` can back up to: connected, and owned by this device's user,
/// since only an owner may mint a hub's host codes.
fn backup_hubs(host_id: &HostId, all: &[Machine]) -> Vec<Machine> {
    all.iter()
        .filter(|m| {
            &m.host_id != host_id
                && is_hub(m)
                && m.role == Some(Role::Owner)
                && m.connection == ConnectionState::Connected
        })
        .cloned()
        .collect()
}

/// "2 sets granted to this machine".
fn granted(sets: Option<usize>) -> String {
    match sets {
        None => String::new(),
        Some(0) => "No sets granted to this machine yet".to_owned(),
        Some(1) => "1 set granted to this machine".to_owned(),
        Some(n) => format!("{n} sets granted to this machine"),
    }
}

fn backup_status(machine: &Machine, link: Option<&Asked<BackupLink>>, all: &[Machine]) -> String {
    let Some(Asked::Answered(BackupLink::Linked(link))) = link else {
        return String::new();
    };
    let Some(hub) = paired_hub(link, all) else {
        return "That hub isn’t on this device".to_owned();
    };
    let online = hub
        .hosts
        .iter()
        .find(|h| h.host_id == machine.host_id)
        .filter(|_| hub.connection == ConnectionState::Connected)
        .map(|h| h.online);
    let replication = hub
        .hub
        .as_ref()
        .and_then(|status| status.hosts.iter().find(|h| h.host_id == machine.host_id));
    // Archived sessions may have expired and moved sessions belong to another machine.
    let held: std::collections::HashSet<_> = hub
        .sessions
        .iter()
        .filter(|s| s.host_id.as_ref() == Some(&machine.host_id))
        .map(|s| &s.session_id)
        .collect();
    let pending = machine
        .sessions
        .iter()
        .filter(|s| {
            !matches!(
                s.status,
                herder_protocol::SessionStatus::Archived | herder_protocol::SessionStatus::Moved
            ) && !held.contains(&s.session_id)
        })
        .count();
    freshness(online, link.backup, pending, replication, Timestamp::now())
}

/// Last batch lag describes the past. Only the live hub can report this link.
fn freshness(
    online: Option<bool>,
    enabled: bool,
    pending: usize,
    replication: Option<&HostReplication>,
    now: Timestamp,
) -> String {
    let Some(online) = online else {
        return "Hub status unavailable".to_owned();
    };
    let link = if online {
        "Connected to hub"
    } else {
        "Disconnected from hub"
    };
    if !enabled {
        return format!("{link} · Backup off");
    }
    match pending {
        0 => {}
        1 => return format!("{link} · 1 session awaiting backup"),
        _ => return format!("{link} · {pending} sessions awaiting backup"),
    }
    let Some(replication) = replication else {
        return format!("{link} · Backup status unavailable");
    };
    let Some(last) = replication.last_event_at else {
        return format!("{link} · Nothing backed up yet");
    };
    let age = crate::lists::age(last, now);
    let delayed = if replication.lag_ms.unwrap_or_default() > 60_000 {
        " · Last batch delayed"
    } else {
        ""
    };
    format!("{link} · Latest backed-up change {age} ago{delayed}")
}

/// About how many turns fit on a machine at once: a core and 2 GB of memory each, leaving a
/// quarter of its cores to everything else.
fn fit(cores: u32, memory_bytes: u64) -> u64 {
    (u64::from(cores) * 3 / 4).min(memory_bytes >> 31).max(1)
}

/// "16 GB, 8 cores · about 6 fit", under "Turns at once".
fn fit_hint(cores: u32, memory_bytes: u64) -> String {
    let memory = (memory_bytes + (1 << 29)) >> 30;
    format!(
        "{memory} GB, {cores} cores · about {} fit",
        fit(cores, memory_bytes)
    )
}

/// An address as a row shows it: a route through a hub names the hub.
pub fn address_label(address: &str, all: &[Machine]) -> String {
    match herder_client_core::route_kind(address.to_owned()) {
        herder_client_core::RouteKind::Hub { hub } => format!(
            "through {}",
            all.iter()
                .find(|m| m.host_id == hub)
                .map_or(hub.to_string(), |m| m.name.clone())
        ),
        _ => address.to_owned(),
    }
}

/// "1h 2m", "3m 4s", "12s".
fn duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m {s}s"),
        _ => format!("{h}h {m}m"),
    }
}

/// A link's verdict from its round trips; `None` until one was measured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub level: Level,
    pub summary: String,
    pub advice: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Good,
    Fair,
    Poor,
}

impl Verdict {
    pub fn of(quality: &ConnectionQuality) -> Option<Self> {
        let average = quality.average_rtt_ms?;
        let (low, high) = (
            quality.min_rtt_ms.unwrap_or(average),
            quality.max_rtt_ms.unwrap_or(average),
        );
        let spread = high.saturating_sub(low);
        let (level, summary, advice) = if quality.missed_pongs > 0 {
            (
                Level::Poor,
                format!(
                    "{} ping{} went unanswered",
                    quality.missed_pongs,
                    if quality.missed_pongs == 1 { "" } else { "s" }
                ),
                "The network drops packets or the machine stalls. Check its load, and its \
                 network or VPN.",
            )
        } else if average >= 300 {
            (
                Level::Poor,
                format!("Slow: {average} ms on average"),
                "Sending and streaming will lag. A direct route (not relayed) or a closer \
                 network helps.",
            )
        } else if spread >= 200 && spread > average {
            (
                Level::Fair,
                format!("Unsteady: {low}–{high} ms"),
                "Round trips vary a lot, often Wi-Fi or a busy uplink.",
            )
        } else if average >= 120 {
            (Level::Fair, format!("Usable: {average} ms on average"), "")
        } else {
            (Level::Good, format!("Fast: {average} ms on average"), "")
        };
        Some(Self {
            level,
            summary,
            advice: advice.to_owned(),
        })
    }
}

/// What the connection card says about a machine, row by row; a row is left out when it has
/// nothing to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionFacts {
    pub rows: Vec<(String, String, bool)>,
}

impl ConnectionFacts {
    fn new(machine: &Machine, all: &[Machine], log: Vec<Change>, now: Timestamp) -> Self {
        let mut rows = Vec::new();
        let mut row =
            |label: &str, value: String, mono: bool| rows.push((label.to_owned(), value, mono));
        let connected = machine.connection == ConnectionState::Connected;
        if let (true, Some(address)) = (connected, &machine.address) {
            row(
                "Route",
                format!("{} · WebSocket", route_name(address, all)),
                false,
            );
            if !matches!(
                herder_client_core::route_kind(address.clone()),
                herder_client_core::RouteKind::Hub { .. }
            ) {
                row("Address", address.clone(), true);
            }
        }
        let quality = &machine.quality;
        if let (true, Some(last)) = (connected, quality.last_rtt_ms) {
            let average = quality
                .average_rtt_ms
                .map(|average| format!(" · {average} ms on average"))
                .unwrap_or_default();
            row("Round trip", format!("{last} ms{average}"), false);
            if let Some(verdict) = Verdict::of(quality).filter(|v| v.level != Level::Good) {
                let said: Vec<&str> = [verdict.summary.as_str(), verdict.advice.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect();
                row("Link", said.join(". "), false);
            }
        }
        if let (true, Some(since)) = (connected, quality.connected_since) {
            row(
                "Connected for",
                duration(now.as_second() - since.as_second()),
                false,
            );
        } else if let Some(last) = log
            .iter()
            .rposition(|change| change.state == ConnectionState::Connected)
            && let Some(end) = log.get(last + 1)
        {
            let seconds = now.as_second() - end.at.as_second();
            row(
                "Last connected",
                if seconds < 60 {
                    "just now".to_owned()
                } else {
                    format!("{} ago", duration(seconds))
                },
                false,
            );
        }
        if quality.reconnects > 0 {
            row(
                "Reconnects",
                format!("{} since the app opened", quality.reconnects),
                false,
            );
        }
        // Behind a hub, only the hub route counts: its own addresses are a shortcut.
        if let Some(through) = crate::hub::ThroughHub::of(machine, all) {
            if let Some(why) = through.why() {
                row("Why", why, false);
            }
        } else if let ConnectionState::Disconnected { error } = &machine.connection
            && !error.is_empty()
        {
            row("Why", explain(error), false);
        }
        Self { rows }
    }

    /// How this device reaches a machine, in full: its route and transport, round trip, how
    /// long it has been up, reconnects and why it is offline. The head of a machine page's
    /// Connection section.
    // screen: connection-card
    fn card(&self) -> gtk::Box {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        card.add_css_class("connection-card");
        // As the design system's key/value list, but wrapped: a reason or advice is a
        // sentence, never cut.
        for (label, value, mono) in &self.rows {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let name = gtk::Label::builder()
                .label(label)
                .xalign(0.0)
                .width_chars(14)
                .valign(gtk::Align::Start)
                .build();
            name.add_css_class("dim-label");
            line.append(&name);
            let value = gtk::Label::builder()
                .label(value)
                .xalign(0.0)
                .wrap(true)
                .selectable(true)
                .hexpand(true)
                .build();
            if *mono {
                value.add_css_class("monospace");
            }
            line.append(&value);
            card.append(&line);
        }
        if self.rows.is_empty() {
            let none = gtk::Label::builder()
                .label("Not connected yet")
                .xalign(0.0)
                .build();
            none.add_css_class("dim-label");
            card.append(&none);
        }
        card
    }
}

/// A disconnection as the user can act on it: a machine reached through a hub this device is
/// not signed in to needs the hub first; a daemon on another protocol version needs one of
/// them updated.
pub(crate) fn explain(error: &str) -> String {
    if error.contains("not signed in to the hub") {
        return "Sign in to your hub first: this device reaches it through the hub.".to_owned();
    }
    let theirs = error.split_once("this daemon speaks ").map(|(_, rest)| {
        rest.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    });
    let ours = error.split_once("protocol version ").map(|(_, rest)| {
        rest.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    });
    match (theirs, ours) {
        (Some(theirs), Some(ours)) => format!(
            "Runs a different herder (protocol {theirs}; this app speaks {ours}). Update one of \
             them to connect."
        ),
        _ => error.to_owned(),
    }
}

/// A machine's connection over its log: how long it has been up, how often it came back,
/// and how long it was down.
struct Health {
    up: Option<i64>,
    reconnects: usize,
    down: i64,
}

/// A stretch of the log that kept failing the same way, or one other state.
#[derive(Clone, Debug, PartialEq)]
struct Run {
    state: ConnectionState,
    at: Timestamp,
    times: u32,
    lasted: i64,
}

impl Health {
    fn new(log: &[Change], now: Timestamp) -> Self {
        let mut down = 0;
        let mut connects = 0;
        for (index, change) in log.iter().enumerate() {
            let end = log.get(index + 1).map_or(now, |next| next.at);
            match change.state {
                ConnectionState::Connected => connects += 1,
                ConnectionState::Disconnected { .. } => {
                    down += end.as_second() - change.at.as_second();
                }
                ConnectionState::Connecting => {}
            }
        }
        let up = log
            .last()
            .filter(|change| change.state == ConnectionState::Connected)
            .map(|change| now.as_second() - change.at.as_second());
        Self {
            up,
            reconnects: connects.max(1) - 1,
            down,
        }
    }

    /// The log with retries that fail alike folded into one run: a failure and the reconnect
    /// attempt after it repeat until something else happens.
    fn runs(log: &[Change], now: Timestamp) -> Vec<Run> {
        let mut runs: Vec<Run> = Vec::new();
        for (index, change) in log.iter().enumerate() {
            let end = log.get(index + 1).map_or(now, |next| next.at);
            let lasted = end.as_second() - change.at.as_second();
            if change.state == ConnectionState::Connecting
                && let (Some(next), Some(last)) = (log.get(index + 1), runs.last_mut())
                && last.state == next.state
                && matches!(last.state, ConnectionState::Disconnected { .. })
            {
                last.lasted += lasted;
                continue;
            }
            if let Some(last) = runs.last_mut()
                && last.state == change.state
                && matches!(change.state, ConnectionState::Disconnected { .. })
            {
                last.times += 1;
                last.lasted += lasted;
                continue;
            }
            runs.push(Run {
                state: change.state.clone(),
                at: change.at,
                times: 1,
                lasted,
            });
        }
        runs
    }
}

/// The link's health since the app opened: uptime, reconnects, round trips and each change.
fn health_view(
    quality: &ConnectionQuality,
    trips: &[Trip],
    log: &[Change],
    now: Timestamp,
) -> gtk::Box {
    let view = gtk::Box::new(gtk::Orientation::Vertical, 10);
    view.add_css_class("link-health");
    let health = Health::new(log, now);
    view.append(&stats(&[
        ("Up for", health.up.map_or("—".to_owned(), duration)),
        ("Reconnects", health.reconnects.to_string()),
        ("Disconnected", duration(health.down)),
    ]));
    view.append(&link_quality(quality, trips));
    for run in Health::runs(log, now).iter().rev() {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let dot = gtk::Box::builder().valign(gtk::Align::Center).build();
        dot.add_css_class("dot");
        dot.add_css_class(crate::window::connection_class(&run.state));
        line.append(&dot);
        let at = clock(run.at);
        let time = gtk::Label::new(Some(&at));
        time.add_css_class("dim-label");
        time.add_css_class("numeric");
        line.append(&time);
        let state = match &run.state {
            ConnectionState::Disconnected { error } if !error.is_empty() => {
                format!("Offline: {}", explain(error))
            }
            state => crate::lists::connection(state).to_owned(),
        };
        let label = gtk::Label::builder()
            .label(state)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .hexpand(true)
            .build();
        line.append(&label);
        if run.times > 1 {
            let times = gtk::Label::new(Some(&format!("×{}", run.times)));
            times.add_css_class("dim-label");
            line.append(&times);
        }
        let lasted = gtk::Label::new(Some(&duration(run.lasted)));
        lasted.add_css_class("dim-label");
        line.append(&lasted);
        line.add_css_class("caption");
        view.append(&line);
    }
    view
}

/// `at` as this device's clock shows it: "14:03:27".
fn clock(at: Timestamp) -> String {
    glib::DateTime::from_unix_local(at.as_second())
        .and_then(|time| time.format("%H:%M:%S"))
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// Numbers over their labels, in a row.
fn stats(items: &[(&str, String)]) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 18);
    for (label, value) in items {
        let stat = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let value = gtk::Label::builder().label(value).xalign(0.0).build();
        value.add_css_class("heading");
        value.add_css_class("numeric");
        stat.append(&value);
        let label = gtk::Label::builder().label(*label).xalign(0.0).build();
        label.add_css_class("dim-label");
        label.add_css_class("caption");
        stat.append(&label);
        row.append(&stat);
    }
    row
}

/// A machine's round trips: the numbers, a verdict, and the recent ones as bars.
// screen: link-quality
fn link_quality(quality: &ConnectionQuality, trips: &[Trip]) -> gtk::Box {
    let view = gtk::Box::new(gtk::Orientation::Vertical, 10);
    view.add_css_class("link-quality");
    let ms = |value: Option<u32>| value.map_or("—".to_owned(), |ms| format!("{ms} ms"));
    view.append(&stats(&[
        ("Round trip", ms(quality.last_rtt_ms)),
        ("Average", ms(quality.average_rtt_ms)),
        (
            "Range",
            match (quality.min_rtt_ms, quality.max_rtt_ms) {
                (Some(low), Some(high)) => format!("{low}–{high} ms"),
                _ => "—".to_owned(),
            },
        ),
        ("Missed", quality.missed_pongs.to_string()),
    ]));
    if trips.len() > 1 {
        let bars = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        bars.set_size_request(-1, 36);
        bars.set_valign(gtk::Align::End);
        let top = trips.iter().map(|t| t.ms).max().unwrap_or(1).max(50);
        for trip in trips {
            let bar = gtk::Box::builder()
                .valign(gtk::Align::End)
                .width_request(4)
                .height_request((36 * trip.ms / top).max(2) as i32)
                .tooltip_text(format!("{} ms at {}", trip.ms, clock(trip.at)))
                .build();
            bar.add_css_class("trip");
            bar.add_css_class(match trip.ms {
                300.. => "poor",
                120.. => "fair",
                _ => "good",
            });
            bars.append(&bar);
        }
        view.append(&bars);
    }
    match Verdict::of(quality) {
        Some(verdict) => {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let dot = gtk::Box::builder()
                .valign(gtk::Align::Start)
                .margin_top(5)
                .build();
            dot.add_css_class("dot");
            dot.add_css_class(match verdict.level {
                Level::Good => "connected",
                Level::Fair => "connecting",
                Level::Poor => "offline",
            });
            line.append(&dot);
            let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let summary = gtk::Label::builder()
                .label(&verdict.summary)
                .xalign(0.0)
                .build();
            summary.add_css_class("heading");
            words.append(&summary);
            if !verdict.advice.is_empty() {
                let advice = gtk::Label::builder()
                    .label(&verdict.advice)
                    .xalign(0.0)
                    .wrap(true)
                    .build();
                advice.add_css_class("dim-label");
                advice.add_css_class("caption");
                words.append(&advice);
            }
            line.append(&words);
            view.append(&line);
        }
        None => {
            let measuring = gtk::Label::builder()
                .label("Measuring…")
                .xalign(0.0)
                .build();
            measuring.add_css_class("dim-label");
            view.append(&measuring);
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Behind a hub, the connection card says why by the hub route alone: nothing while the
    /// machine is on its way through it, whatever its own addresses said.
    #[test]
    fn behind_a_hub_the_card_says_why_by_the_hub_route_alone() {
        let mut hub = crate::lists::tests::machine("hub", "home-hub", Vec::new());
        hub.hosts = vec![
            serde_json::from_value(
                serde_json::json!({ "host_id": "laptop", "host_name": "laptop",
                "online": true, "last_seen": "2026-12-01T00:00:00Z" }),
            )
            .expect("a host"),
        ];
        let mut laptop = crate::lists::tests::machine("laptop", "laptop", Vec::new());
        laptop.addresses = vec!["10.0.4.2:7447".to_owned(), "hub://hub".to_owned()];
        laptop.connection = ConnectionState::Disconnected {
            error: "10.0.4.2:7447: timed out".to_owned(),
        };
        let now: Timestamp = "2026-12-01T12:00:00Z".parse().expect("a time");
        let why = |laptop: &Machine| {
            ConnectionFacts::new(laptop, &[hub.clone(), laptop.clone()], Vec::new(), now)
                .rows
                .into_iter()
                .find(|row| row.0 == "Why")
                .map(|row| row.1)
        };
        assert_eq!(why(&laptop), None);
        laptop.connection = ConnectionState::Disconnected {
            error: "10.0.4.2:7447: timed out; hub://hub: the host refused the relay".to_owned(),
        };
        assert_eq!(
            why(&laptop).as_deref(),
            Some("home-hub can’t reach it: the host refused the relay")
        );
    }

    /// A machine reached through a hub this device is not signed in to says to sign in to the
    /// hub first, however many other routes failed beside it.
    #[test]
    fn a_machine_behind_a_hub_not_signed_in_to_asks_for_the_hub_first() {
        let error = "100.124.135.114:7447: no answer in 5s; hub://h-hub: this device is not \
                     signed in to the hub h-hub, which this machine is reached through: sign in \
                     to your hub first";
        assert_eq!(
            explain(error),
            "Sign in to your hub first: this device reaches it through the hub."
        );
        assert_eq!(explain("refused"), "refused");
    }

    fn quality(average: u32, low: u32, high: u32, missed: u32) -> ConnectionQuality {
        ConnectionQuality {
            last_rtt_ms: Some(average),
            average_rtt_ms: Some(average),
            min_rtt_ms: Some(low),
            max_rtt_ms: Some(high),
            missed_pongs: missed,
            ..ConnectionQuality::default()
        }
    }

    #[test]
    fn a_links_verdict_reads_its_round_trips() {
        assert_eq!(Verdict::of(&ConnectionQuality::default()), None);
        let said = |q| Verdict::of(&q).map(|v| (v.level, v.summary));
        assert_eq!(
            said(quality(40, 30, 50, 0)),
            Some((Level::Good, "Fast: 40 ms on average".to_owned()))
        );
        assert_eq!(
            said(quality(150, 140, 160, 0)),
            Some((Level::Fair, "Usable: 150 ms on average".to_owned()))
        );
        assert_eq!(
            said(quality(100, 20, 400, 0)),
            Some((Level::Fair, "Unsteady: 20–400 ms".to_owned()))
        );
        assert_eq!(
            said(quality(320, 300, 340, 0)),
            Some((Level::Poor, "Slow: 320 ms on average".to_owned()))
        );
        assert_eq!(
            said(quality(40, 30, 50, 2)),
            Some((Level::Poor, "2 pings went unanswered".to_owned()))
        );
    }

    #[test]
    fn what_fits_on_a_machine_and_how_far_its_backup_got() {
        assert_eq!(fit_hint(8, 16 << 30), "16 GB, 8 cores · about 6 fit");
        assert_eq!(fit_hint(2, 1 << 30), "1 GB, 2 cores · about 1 fit");
        let now: Timestamp = "2026-12-01T12:00:00Z".parse().expect("a time");
        let replication = |lag| HostReplication {
            host_id: HostId::new("devbox"),
            sessions: 1,
            events: 1,
            last_event_at: Some("2026-12-01T11:57:00Z".parse().expect("a time")),
            lag_ms: Some(lag),
        };
        assert_eq!(
            freshness(Some(true), true, 2, Some(&replication(10)), now),
            "Connected to hub · 2 sessions awaiting backup"
        );
        assert_eq!(
            freshness(Some(false), true, 0, Some(&replication(10)), now),
            "Disconnected from hub · Latest backed-up change 3m ago"
        );
        assert_eq!(
            freshness(Some(true), true, 0, Some(&replication(90_000)), now),
            "Connected to hub · Latest backed-up change 3m ago · Last batch delayed"
        );
        assert_eq!(
            freshness(None, true, 0, Some(&replication(10)), now),
            "Hub status unavailable"
        );
        assert_eq!(
            freshness(Some(true), false, 0, None, now),
            "Connected to hub · Backup off"
        );
    }

    #[test]
    fn retries_that_fail_alike_fold_into_one_run() {
        let at = |s: &str| -> Timestamp { s.parse().expect("a time") };
        let offline = || ConnectionState::Disconnected {
            error: "refused".to_owned(),
        };
        let log = vec![
            Change {
                state: ConnectionState::Connected,
                at: at("2026-12-01T12:00:00Z"),
            },
            Change {
                state: offline(),
                at: at("2026-12-01T12:01:00Z"),
            },
            Change {
                state: ConnectionState::Connecting,
                at: at("2026-12-01T12:01:05Z"),
            },
            Change {
                state: offline(),
                at: at("2026-12-01T12:01:06Z"),
            },
            Change {
                state: ConnectionState::Connected,
                at: at("2026-12-01T12:02:00Z"),
            },
        ];
        let now = at("2026-12-01T12:03:00Z");
        let runs = Health::runs(&log, now);
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1].times, 2);
        assert_eq!(runs[1].lasted, 60);
        let health = Health::new(&log, now);
        assert_eq!(
            (health.up, health.reconnects, health.down),
            (Some(60), 1, 59)
        );
    }
}
