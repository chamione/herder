//! A machine's page, as Hub opens it: its connection, its address, what runs on it and its
//! herder, and what to do with it (reconnect, rename, forget); a hub's hosts under it. **Add a
//! Machine** signs this device in to the machines
//! of a `herder://fleet` link an app of yours shares, or to one machine by its address and
//! fingerprint, as `herder login` does: an app of yours approves this device with its passkey.
//! A link's hub is reached through the sign-in pass the link carries, so this device joins
//! from anywhere, and the machines behind the hub through it.
//! Each card lists the machine's provider accounts; an owner removes one there, unless the
//! machine's hub gives it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::str::FromStr;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{
    ConnectionState, FleetLink, FleetMachine, LoginUri, Machine, RouteChoice, WireGuardTunnel,
};
use herder_protocol::{Account, AccountId, HostId, Provider, Role, SessionStatus};

use crate::destructive::{self, Removal, Scope};
use crate::{design, lists};

/// What Hub and the machines' pages do to the profile; the app's client, a fake in tests.
pub trait MachineOps {
    /// Connects to the machine again now.
    fn reconnect(&self, host_id: HostId);
    /// Shows the machine by `name` on this device.
    fn rename(&self, host_id: HostId, name: String) -> Result<(), String>;
    /// Removes the machine from this device.
    fn forget(&self, host_id: HostId) -> Result<(), String>;
    /// Signs this device in to `machine`: `shown` gets the code an app of yours approves,
    /// `done` the machine's name, or why it failed.
    fn log_in(
        &self,
        machine: FleetMachine,
        shown: Box<dyn Fn(String)>,
        done: Box<dyn FnOnce(Result<String, String>)>,
    );
    /// The `herder://fleet` link of every machine this device has, for another device of yours
    /// (`Client::share`); `done` gets it, or why there is none.
    fn share(&self, done: Box<dyn FnOnce(Result<FleetLink, String>)>);
    /// Turns herder's WireGuard on the hub `host_id` on or off for this device; `done` says
    /// how it went.
    fn set_hub_wireguard(
        &self,
        host_id: HostId,
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>)>,
    );
    /// Starts installing or updating `provider`'s CLI on `host_id`, in a terminal there that
    /// outlives this device's view of it; `done` says whether it started.
    fn install_provider(
        &self,
        host_id: HostId,
        provider: Provider,
        done: Box<dyn FnOnce(Result<(), String>)>,
    );
    /// Sets the machine's addresses, in the order they are tried.
    fn set_addresses(&self, host_id: HostId, addresses: Vec<String>) -> Result<(), String>;
    /// Puts `address` first and reconnects through it now; `done` says why when it failed or
    /// another address answered.
    fn connect_through(
        &self,
        host_id: HostId,
        address: String,
        done: Box<dyn FnOnce(Result<(), String>)>,
    );
    /// Pins `address`, one of the machine's, as the only one dialled, never dials it, or puts
    /// it back in the race.
    fn set_route(
        &self,
        host_id: HostId,
        address: String,
        choice: RouteChoice,
    ) -> Result<(), String>;
    /// The WireGuard configs herder's connections may run through: imported, then the hubs'.
    fn wireguard_tunnels(&self) -> Vec<WireGuardTunnel>;
    /// Imports a WireGuard config's text as `name`.
    fn import_wireguard(&self, name: String, config: String) -> Result<(), String>;
    fn remove_wireguard(&self, id: String) -> Result<(), String>;
    /// Sends `headers` on the upgrade of `address`, one of the machine's tunnels; none
    /// removes them.
    fn set_address_headers(
        &self,
        host_id: HostId,
        address: String,
        headers: HashMap<String, String>,
    ) -> Result<(), String>;
    /// Signs in with a browser to the login proxy in front of `address`, one of the
    /// machine's tunnels: `open` gets the page to open, `done` how it went.
    fn front_door_sign_in(
        &self,
        host_id: HostId,
        address: String,
        open: Box<dyn FnOnce(String)>,
        done: Box<dyn FnOnce(Result<(), String>)>,
    );
}

/// A machine's page and what it does to the profile: its card, and adding a machine.
/// Cheap to clone.
#[derive(Clone, Default)]
pub struct Machines {
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    ops: Option<Rc<dyn MachineOps>>,
    remove_account: Option<RemoveAccount>,
}

/// Removes an account from a machine; a refusal shows where commands' refusals do.
pub type RemoveAccount = Rc<dyn Fn(HostId, AccountId)>;

impl Machines {
    pub fn set_ops(&self, ops: Rc<dyn MachineOps>) {
        self.state.borrow_mut().ops = Some(ops);
    }

    pub fn ops(&self) -> Option<Rc<dyn MachineOps>> {
        self.state.borrow().ops.clone()
    }

    /// What a confirmed Remove Account does.
    pub fn set_remove_account(&self, remove: RemoveAccount) {
        self.state.borrow_mut().remove_account = Some(remove);
    }

    /// The machine's page: its name, connection and what to do with it, what runs on it and
    /// its herder, a hub's hosts and the machine's accounts.
    // screen: machine-page
    pub fn card(&self, machine: &Machine) -> gtk::Box {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let name = gtk::Label::builder()
            .label(&machine.name)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        name.add_css_class("title-4");
        let title = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        title.append(&name);
        let status = design::status(&status_words(machine), connection_tone(&machine.connection));
        status.set_valign(gtk::Align::Center);
        title.append(&status);

        let address = machine
            .address
            .clone()
            .or_else(|| machine.addresses.first().cloned())
            .unwrap_or_default();
        let address = gtk::Label::builder().label(&address).xalign(0.0).build();
        address.add_css_class("monospace");
        address.add_css_class("dim-label");
        let facts = gtk::Label::builder()
            .label(facts(machine))
            .xalign(0.0)
            .wrap(true)
            .build();
        facts.add_css_class("dim-label");
        let about = gtk::Box::new(gtk::Orientation::Vertical, 2);
        about.append(&title);
        about.append(&address);
        about.append(&facts);
        card.append(&about);

        // Under the facts, so a long name never gives way to them. Reconnect is the offline
        // callout's own when it shows.
        let failed = matches!(&machine.connection,
            ConnectionState::Disconnected { error } if !error.is_empty());
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for (label, kind, act) in [
            ("Reconnect", design::Kind::Secondary, Act::Reconnect),
            ("Rename…", design::Kind::Secondary, Act::Rename),
            ("Forget…", design::Kind::Danger, Act::Forget),
        ] {
            if failed && act == Act::Reconnect {
                continue;
            }
            let button = design::button(label, kind);
            let page = self.clone();
            let host_id = machine.host_id.clone();
            let name = machine.name.clone();
            button.connect_clicked(move |button| page.act(button, act, &host_id, &name));
            actions.append(&button);
        }
        card.append(&actions);

        // Why it is offline, with the way to try again.
        if let ConnectionState::Disconnected { error } = &machine.connection
            && !error.is_empty()
        {
            let retry = design::button("Reconnect", design::Kind::Secondary);
            let ops = self.ops();
            let host_id = machine.host_id.clone();
            retry.connect_clicked(move |_| {
                if let Some(ops) = &ops {
                    ops.reconnect(host_id.clone());
                }
            });
            card.append(&design::callout(
                design::Tone::Warning,
                "Not connected",
                error,
                &[retry],
            ));
        }

        if !machine.hosts.is_empty() {
            let hosts = design::group("Machines on this hub", None);
            for host in &machine.hosts {
                let (words, tone) = if host.online {
                    ("Online", design::Tone::Success)
                } else {
                    ("Offline", design::Tone::Neutral)
                };
                hosts.add(&design::data_row(
                    &host.host_name,
                    "",
                    &design::mark(Some("computer-symbolic"), ""),
                    &[design::status(words, tone).upcast()],
                    false,
                ));
            }
            card.append(&hosts);
        }
        // Hub is the hub's logins, listed one by one: nothing to show or remove of its own.
        let listed: Vec<&Account> = machine.accounts.iter().filter(|a| !a.hub_proxy).collect();
        if !listed.is_empty() {
            let accounts = design::group("Accounts", None);
            let owner = machine.role == Some(Role::Owner);
            for account in listed {
                accounts.add(&self.account_row(machine, account, owner));
            }
            card.append(&accounts);
        }
        card
    }

    /// An account of `machine`: its label, provider and login, and for an owner a remove
    /// button, which a hub's login has not: it is removed on the hub, which its tag says.
    fn account_row(&self, machine: &Machine, account: &Account, owner: bool) -> adw::ActionRow {
        let mut about = vec![account.provider.as_str().to_owned()];
        if let Some(email) = &account.email {
            about.push(email.clone());
        }
        let mut suffixes: Vec<gtk::Widget> = Vec::new();
        if account.hub_login.is_some() {
            suffixes.push(design::scope_tag(&design::Scope::Hub(String::new())).upcast());
        }
        if owner && account.hub_login.is_none() {
            let remove = design::icon_button("user-trash-symbolic", "Remove account…");
            let page = self.clone();
            let host_id = machine.host_id.clone();
            let machine = machine.name.clone();
            let account = account.clone();
            remove.connect_clicked(move |button| {
                page.remove_account(button, &host_id, &machine, &account);
            });
            suffixes.push(remove.upcast());
        }
        let initial: String = account.label.chars().take(1).collect();
        design::data_row(
            &account.label,
            &about.join(" · "),
            &design::mark(None, &initial),
            &suffixes,
            false,
        )
    }

    /// Asks before removing `account` from the machine `host_id`, named `machine`: the
    /// daemon refuses while its sessions are unarchived, and keeps its login.
    fn remove_account(
        &self,
        anchor: &gtk::Button,
        host_id: &HostId,
        machine: &str,
        account: &Account,
    ) {
        let Some(remove) = self.state.borrow().remove_account.clone() else {
            return;
        };
        let removal = account_removal(account, machine);
        let (host_id, account_id) = (host_id.clone(), account.account_id.clone());
        destructive::confirm(anchor, &removal, move || {
            remove(host_id.clone(), account_id.clone());
        });
    }

    fn act(&self, anchor: &gtk::Button, act: Act, host_id: &HostId, name: &str) {
        let Some(ops) = self.state.borrow().ops.clone() else {
            return;
        };
        match act {
            Act::Reconnect => ops.reconnect(host_id.clone()),
            Act::Rename => {
                let entry = gtk::Entry::builder()
                    .text(name)
                    .activates_default(true)
                    .build();
                let dialog = adw::AlertDialog::builder()
                    .heading("Rename machine")
                    .body("The name this device shows the machine by.")
                    .extra_child(&entry)
                    .default_response("rename")
                    .close_response("cancel")
                    .build();
                dialog.add_responses(&[("cancel", "Cancel"), ("rename", "Rename")]);
                dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
                let host_id = host_id.clone();
                dialog.connect_response(Some("rename"), move |_, _| {
                    let name = entry.text().trim().to_owned();
                    if !name.is_empty()
                        && let Err(err) = ops.rename(host_id.clone(), name)
                    {
                        glib::g_warning!("herder", "renaming: {err}");
                    }
                });
                dialog.present(Some(anchor));
            }
            Act::Forget => {
                let removal = Removal::new("Forget", "machine", name, Scope::Device)
                    .on()
                    .also("The machine and its sessions keep running; your other devices still show it.")
                    .undo("Add it again to see it here.");
                let host_id = host_id.clone();
                destructive::confirm(anchor, &removal, move || {
                    if let Err(err) = ops.forget(host_id.clone()) {
                        glib::g_warning!("herder", "forgetting: {err}");
                    }
                });
            }
        }
    }

    /// Asks for a `herder://fleet` link, or an address and fingerprint, and signs in to each
    /// machine it names, showing the code an app of yours approves.
    /// `opened` is a link opened with the app, filled in.
    // screen: add-machine
    // screen: join-fleet
    pub fn add_machine(&self, parent: &impl IsA<gtk::Widget>, opened: &str) {
        let Some(ops) = self.state.borrow().ops.clone() else {
            return;
        };
        let entry = |placeholder: &str, text: &str| {
            let entry = gtk::Entry::builder()
                .placeholder_text(placeholder)
                .text(text)
                .hexpand(true)
                .build();
            entry.add_css_class("monospace");
            entry
        };
        let link = entry("herder://fleet?…", opened);
        link.set_activates_default(true);
        let address = entry("host:port", "");
        let fingerprint = entry("SHA-256 fingerprint", "");
        let by_address = gtk::Box::new(gtk::Orientation::Vertical, 6);
        by_address.append(&address);
        by_address.append(&fingerprint);
        let expander = gtk::Expander::builder()
            .label("Or by address and fingerprint")
            .child(&by_address)
            .build();
        let message = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .visible(false)
            .build();
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 10);
        fields.append(&link);
        fields.append(&expander);
        fields.append(&message);
        let dialog = adw::AlertDialog::builder()
            .heading("Add a machine")
            .body(
                "On your iPhone or Mac, open herder and tap Add › A device of yours, then Copy \
                 Link, and paste it here. That device then approves this one with your passkey.",
            )
            .extra_child(&fields)
            .default_response("sign-in")
            .close_response("close")
            .build();
        dialog.add_responses(&[("close", "Close"), ("sign-in", "Sign in")]);
        dialog.set_response_appearance("sign-in", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("sign-in", targets(opened, "", "").is_ok());
        let enable = {
            let dialog = dialog.clone();
            let (link, address, fingerprint) = (link.clone(), address.clone(), fingerprint.clone());
            move || {
                dialog.set_response_enabled(
                    "sign-in",
                    targets(&link.text(), &address.text(), &fingerprint.text()).is_ok(),
                );
            }
        };
        for entry in [&link, &address, &fingerprint] {
            let enable = enable.clone();
            entry.connect_changed(move |_| enable());
        }
        let page = self.clone();
        dialog.connect_response(Some("sign-in"), move |dialog, _| {
            // The dialog stays to show the code: a response closes it unless stopped.
            dialog.set_can_close(false);
            let machines = match targets(&link.text(), &address.text(), &fingerprint.text()) {
                Ok(machines) => machines,
                Err(err) => {
                    show(&message, &err, true);
                    dialog.set_can_close(true);
                    return;
                }
            };
            dialog.set_response_enabled("sign-in", false);
            show(&message, "Connecting…", false);
            page.sign_in(&ops, dialog, &message, machines);
        });
        let closing = dialog.clone();
        dialog.connect_response(Some("close"), move |_, _| {
            closing.set_can_close(true);
            closing.force_close();
        });
        dialog.present(Some(parent));
    }

    /// Signs in to each of `machines` in turn, then lets the dialog close.
    fn sign_in(
        &self,
        ops: &Rc<dyn MachineOps>,
        dialog: &adw::AlertDialog,
        message: &gtk::Label,
        mut machines: Vec<FleetMachine>,
    ) {
        if machines.is_empty() {
            dialog.set_can_close(true);
            return;
        }
        let machine = machines.remove(0);
        let shown = {
            let message = message.clone();
            let name = machine.name.clone();
            Box::new(move |code: String| {
                let on = name
                    .as_ref()
                    .map(|name| format!(" to sign in to {name}"))
                    .unwrap_or_default();
                show(
                    &message,
                    &format!(
                        "Approve this device{on} in a herder app of yours, with the code \
                         {code}. Check the app shows the same code. No app? Run /approve {code} \
                         where your passkey is."
                    ),
                    false,
                );
            })
        };
        let done = {
            let page = self.clone();
            let ops = Rc::clone(ops);
            let dialog = dialog.clone();
            let message = message.clone();
            Box::new(move |result: Result<String, String>| match result {
                Ok(name) => {
                    show(&message, &format!("Signed in to {name}."), false);
                    if machines.is_empty() {
                        dialog.set_can_close(true);
                        dialog.set_response_label("close", "Done");
                    } else {
                        page.sign_in(&ops, &dialog, &message, machines);
                    }
                }
                Err(err) => {
                    show(&message, &err, true);
                    dialog.set_can_close(true);
                    dialog.set_response_enabled("sign-in", true);
                }
            })
        };
        ops.log_in(machine, shown, done);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Reconnect,
    Rename,
    Forget,
}

fn show(message: &gtk::Label, text: &str, error: bool) {
    message.set_label(text);
    message.set_visible(true);
    if error {
        message.add_css_class("error");
    } else {
        message.remove_css_class("error");
    }
}

/// The machines to sign in to: a fleet link's, a login link's, else the one at `address`.
pub fn targets(link: &str, address: &str, fingerprint: &str) -> Result<Vec<FleetMachine>, String> {
    let link = link.trim();
    if !link.is_empty() {
        if let Ok(fleet) = FleetLink::from_str(link) {
            return Ok(fleet.machines);
        }
        return LoginUri::from_str(link)
            .map(|login| vec![FleetMachine::at(login.hosts, login.fingerprint)])
            .map_err(|err| err.to_string());
    }
    let (address, fingerprint) = (address.trim(), fingerprint.trim());
    if address.is_empty() || fingerprint.is_empty() {
        return Err("Paste a link, or give an address and a fingerprint.".to_owned());
    }
    let fingerprint: String = fingerprint
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .collect::<String>()
        .to_lowercase();
    if fingerprint.len() != 64 {
        return Err("A fingerprint is 64 hex digits.".to_owned());
    }
    Ok(vec![FleetMachine::at(
        vec![address.to_owned()],
        fingerprint,
    )])
}

/// A machine's connection in words, with its round trip when connected.
/// The connection in a word or two, with the last round trip: "Connected · 38 ms".
fn status_words(machine: &Machine) -> String {
    match (&machine.connection, machine.quality.last_rtt_ms) {
        (ConnectionState::Connected, Some(rtt)) => format!("Connected · {rtt} ms"),
        (state, _) => lists::connection(state).to_owned(),
    }
}

fn connection_tone(state: &ConnectionState) -> design::Tone {
    match state {
        ConnectionState::Connected => design::Tone::Success,
        ConnectionState::Connecting => design::Tone::Warning,
        ConnectionState::Disconnected { .. } => design::Tone::Danger,
    }
}

/// What it is to you, what runs on it and its herder: "Owner · 4 running · 13 sessions ·
/// herder 0.16.0 · CPU 18%".
fn facts(machine: &Machine) -> String {
    let running = machine
        .sessions
        .iter()
        .filter(|head| head.status == SessionStatus::Running)
        .count();
    let mut facts = Vec::new();
    if !machine.hosts.is_empty() {
        facts.push("Hub".to_owned());
    }
    if let Some(role) = machine.role {
        facts.push(
            match role {
                Role::Owner => "Owner",
                Role::Member => "Member",
            }
            .to_owned(),
        );
    }
    facts.push(match (machine.sessions.len(), running) {
        (1, _) => "1 session".to_owned(),
        (total, 0) => format!("{total} sessions"),
        (total, running) => format!("{running} running · {total} sessions"),
    });
    if let Some(version) = &machine.herder_version {
        facts.push(format!("herder {version}"));
    }
    if let Some(resources) = &machine.resources {
        facts.push(format!("CPU {:.0}%", resources.cpu_percent));
    }
    facts.join(" · ")
}

/// What removing `account` from the machine `machine` asks: only that machine loses it.
pub fn account_removal(account: &Account, machine: &str) -> Removal {
    let provider = crate::draft::provider_name(&account.provider);
    let identity = account.email.as_deref().unwrap_or(&account.label);
    let detail = if account.label.eq_ignore_ascii_case(identity) {
        ""
    } else {
        &account.label
    };
    let (object, recovery) = match (&account.endpoint, &account.key_secret) {
        (None, _) => (
            format!("{provider} login"),
            format!("The sign-in stays on {machine}’s disk, so adding it again is instant."),
        ),
        (Some(_), Some(_)) => (
            format!("{provider} endpoint"),
            "Its key stays on the hub, so adding it again is instant.".to_owned(),
        ),
        (Some(_), None) => (
            format!("{provider} endpoint"),
            "Add it again with its endpoint and key.".to_owned(),
        ),
    };
    Removal::new(
        "Remove",
        &object,
        identity,
        Scope::Machine(machine.to_owned()),
    )
    .detail(detail)
    .also("Other machines and the hub are not changed.")
    .undo(recovery)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_is_named_by_a_link_or_its_address_and_fingerprint() {
        let fingerprint = "ab".repeat(32);
        let machines = targets("", "box.lan:7447", &fingerprint.to_uppercase()).expect("one");
        assert_eq!(machines.len(), 1);
        assert_eq!(machines[0].hosts, ["box.lan:7447"]);
        assert_eq!(machines[0].fingerprint, fingerprint);
        assert!(targets("", "box.lan:7447", "abc").is_err());
        assert!(targets("", "", "").is_err());
        assert!(targets("not a link", "", "").is_err());
    }
}
