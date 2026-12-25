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
    ConnectionState, FleetLink, FleetMachine, GatewayState, LoginUri, Machine, RouteChoice,
    WireGuardTunnel,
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
        done: Box<dyn FnOnce(Result<String, Failed>)>,
    );
    /// The `herder://fleet` link of every machine this device has, for another device of yours
    /// (`Client::share`); `done` gets it, or why there is none.
    fn share(&self, done: Box<dyn FnOnce(Result<FleetLink, String>)>);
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
    /// How connections to other machines leave this device: through the herder that runs on
    /// it, else directly.
    fn gateway(&self) -> GatewayState {
        GatewayState::Direct
    }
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
    /// Why the last sign-in to a machine failed, by its fingerprint, for its row on Hub.
    failures: HashMap<String, String>,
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

    /// Why the last sign-in to the machine with `fingerprint` failed; `None` when it did not.
    pub fn failure(&self, fingerprint: &str) -> Option<String> {
        self.state.borrow().failures.get(fingerprint).cloned()
    }

    /// Signs this computer in to `machine`, one of yours it is not on, from its row on Hub:
    /// the code an app of yours approves, then how it went, with Try Again. `after` runs once
    /// each try ends, so the row says how it went.
    pub fn sign_in_to(
        &self,
        parent: &impl IsA<gtk::Widget>,
        machine: FleetMachine,
        after: Rc<dyn Fn()>,
    ) {
        let Some(ops) = self.ops() else {
            return;
        };
        let name = machine
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .or_else(|| machine.hosts.first().cloned())
            .unwrap_or_default();
        let message = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .visible(false)
            .build();
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Sign in to {name}"))
            .body("An app of yours approves this computer with your passkey.")
            .extra_child(&message)
            .default_response("sign-in")
            .close_response("close")
            .build();
        dialog.add_responses(&[("close", "Close"), ("sign-in", "Sign in")]);
        dialog.set_response_appearance("sign-in", adw::ResponseAppearance::Suggested);
        let page = self.clone();
        dialog.connect_response(Some("sign-in"), move |dialog, _| {
            // The dialog stays to show the code: a response closes it unless stopped.
            dialog.set_can_close(false);
            dialog.set_response_enabled("sign-in", false);
            show(&message, "Connecting…", false);
            let tries = Tries {
                total: 1,
                failed: Vec::new(),
                left: Rc::default(),
                after: Some(Rc::clone(&after)),
                through_hub: false,
            };
            page.sign_in(&ops, dialog, &message, vec![machine.clone()], tries);
        });
        let closing = dialog.clone();
        dialog.connect_response(Some("close"), move |_, _| {
            closing.set_can_close(true);
            closing.force_close();
        });
        dialog.present(Some(parent));
    }

    /// What a confirmed Remove Account does.
    pub fn set_remove_account(&self, remove: RemoveAccount) {
        self.state.borrow_mut().remove_account = Some(remove);
    }

    /// The machine's page: its name, connection and what to do with it, what runs on it and
    /// its herder, a hub's hosts and the machine's accounts.
    // screen: machine-page
    /// `all` are every machine, its hub among them: behind a hub, only the hub route counts.
    pub fn card(&self, machine: &Machine, all: &[Machine]) -> gtk::Box {
        let through_hub = crate::hub::ThroughHub::of(machine, all);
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
        let status = match through_hub.as_ref().and_then(crate::hub::ThroughHub::state) {
            Some(state) => design::status(&state, design::Tone::Warning),
            None => design::status(&status_words(machine), connection_tone(&machine.connection)),
        };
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
        // Why it is offline, said with the way to try again below: behind a hub, by the hub
        // route alone.
        let why = match (&through_hub, &machine.connection) {
            (Some(through), _) => through.why(),
            (None, ConnectionState::Disconnected { error }) if !error.is_empty() => {
                Some(crate::machine_page::explain(error))
            }
            _ => None,
        };
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for (label, kind, act) in [
            ("Reconnect", design::Kind::Secondary, Act::Reconnect),
            ("Rename…", design::Kind::Secondary, Act::Rename),
            ("Forget…", design::Kind::Danger, Act::Forget),
        ] {
            if why.is_some() && act == Act::Reconnect {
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

        if let Some(why) = why {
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
                &why,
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
        let import_ops = Rc::clone(&ops);
        // The import sheet goes over the window, where it stacks above this dialog.
        let window = parent.as_ref().clone().upcast::<gtk::Widget>();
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
            .heading("Add machine")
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
        // The machines Try Again signs in to: those the last try left.
        let left: Rc<RefCell<Vec<FleetMachine>>> = Rc::default();
        for entry in [&link, &address, &fingerprint] {
            let left = Rc::clone(&left);
            entry.connect_changed(move |_| left.borrow_mut().clear());
        }
        let page = self.clone();
        let start: Rc<dyn Fn(&adw::AlertDialog)> = Rc::new(move |dialog: &adw::AlertDialog| {
            let again = std::mem::take(&mut *left.borrow_mut());
            let machines = if again.is_empty() {
                targets(&link.text(), &address.text(), &fingerprint.text())
            } else {
                Ok(again)
            };
            let machines = match machines {
                Ok(machines) => machines,
                Err(err) => {
                    show(&message, &err, true);
                    dialog.set_can_close(true);
                    return;
                }
            };
            dialog.set_response_enabled("sign-in", false);
            let connecting = if tunnelled(ops.as_ref()) {
                "Connecting through WireGuard…"
            } else {
                "Connecting…"
            };
            show(&message, connecting, false);
            let tries = Tries {
                total: machines.len(),
                failed: Vec::new(),
                left: Rc::clone(&left),
                after: None,
                through_hub: false,
            };
            page.sign_in(&ops, dialog, &message, machines, tries);
        });
        {
            let start = Rc::clone(&start);
            dialog.connect_response(Some("sign-in"), move |dialog, _| {
                // The dialog stays to show the code: a response closes it unless stopped.
                dialog.set_can_close(false);
                start(dialog);
            });
        }
        // Away from home, the router's WireGuard config, brought here: once imported, the
        // machines that could not be reached are tried again through it.
        dialog.connect_response(Some("wireguard"), move |dialog, _| {
            dialog.set_can_close(false);
            let ops = Rc::clone(&import_ops);
            let (start, retrying) = (Rc::clone(&start), dialog.clone());
            crate::remote_page::import_wireguard(&window, ops, move || {
                retrying.set_can_close(false);
                start(&retrying);
            });
        });
        let closing = dialog.clone();
        dialog.connect_response(Some("close"), move |_, _| {
            closing.set_can_close(true);
            closing.force_close();
        });
        dialog.present(Some(parent));
    }

    /// Signs in to each of `machines` in turn, past one that fails, then lets the dialog
    /// close: Done once all are on this device, else what is left in one line, and Try Again,
    /// which tries those.
    fn sign_in(
        &self,
        ops: &Rc<dyn MachineOps>,
        dialog: &adw::AlertDialog,
        message: &gtk::Label,
        mut machines: Vec<FleetMachine>,
        mut tries: Tries,
    ) {
        if machines.is_empty() && !tries.through_hub {
            // On the hub now, the machines behind it are reached through it, in the same pass.
            let again = behind_hub(&tries.failed, tries.total);
            tries.through_hub = true;
            if !again.is_empty() {
                tries.failed.retain(|(machine, _)| {
                    !again.iter().any(|m| m.fingerprint == machine.fingerprint)
                });
                return self.sign_in(ops, dialog, message, again, tries);
            }
        }
        if machines.is_empty() {
            dialog.set_can_close(true);
            // What is left shows on Hub, with Sign in, once the dialog closes.
            let failed: Vec<FleetMachine> = tries.failed.iter().map(|(m, _)| m.clone()).collect();
            Left::here().keep(&failed, &[]);
            if let Some(after) = &tries.after {
                after();
            }
            match left_line(&tries.failed, tries.total, tunnelled(ops.as_ref())) {
                None => dialog.set_response_label("close", "Done"),
                Some(line) => {
                    show(message, &line, true);
                    let away = tries
                        .failed
                        .iter()
                        .any(|(_, why)| matches!(why, Failed::Unreachable(_)));
                    if away && !dialog.has_response("wireguard") {
                        dialog.add_response("wireguard", "Import WireGuard config…");
                    }
                    *tries.left.borrow_mut() = tries.failed.into_iter().map(|(m, _)| m).collect();
                    dialog.set_response_label("sign-in", "Try again");
                    dialog.set_response_enabled("sign-in", true);
                }
            }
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
            let tried = machine.clone();
            Box::new(move |result: Result<String, Failed>| {
                match result {
                    Ok(name) => {
                        page.state.borrow_mut().failures.remove(&tried.fingerprint);
                        Left::here().keep(&[], std::slice::from_ref(&tried.fingerprint));
                        show(&message, &format!("Signed in to {name}."), false);
                    }
                    Err(failed) => {
                        page.state
                            .borrow_mut()
                            .failures
                            .insert(tried.fingerprint.clone(), failure_line(&tried, &failed));
                        tries.failed.push((tried, failed));
                    }
                }
                page.sign_in(&ops, &dialog, &message, machines, tries);
            })
        };
        ops.log_in(machine, shown, done);
    }
}

/// Whether this computer holds a WireGuard config of the user's own server, which every
/// machine is then tried through.
fn tunnelled(ops: &dyn MachineOps) -> bool {
    ops.wireguard_tunnels()
        .iter()
        .any(|tunnel| tunnel.kind == herder_client_core::WireGuardKind::Imported)
}

/// Where signing in to a link's machines stands.
struct Tries {
    /// How many machines this try signs in to.
    total: usize,
    /// Those that failed so far, and why.
    failed: Vec<(FleetMachine, Failed)>,
    /// Where the machines Try Again signs in to go.
    left: Rc<RefCell<Vec<FleetMachine>>>,
    /// Runs once every machine was tried.
    after: Option<Rc<dyn Fn()>>,
    /// Whether the machines behind the hub were tried again through it, once on it.
    through_hub: bool,
}

/// Of `failed`, the machines to try again through the hub once this computer is on it: each
/// that failed only as it was not yet. None when no machine of the try was signed in to, as
/// then no hub was.
fn behind_hub(failed: &[(FleetMachine, Failed)], total: usize) -> Vec<FleetMachine> {
    if failed.len() >= total {
        return Vec::new();
    }
    failed
        .iter()
        .filter(|(machine, why)| {
            matches!(why, Failed::Unreachable(reason)
                if cause(machine, reason, false) == Cause::SignInToHub)
        })
        .map(|(machine, _)| machine.clone())
        .collect()
}

/// The machines signing in left, kept in a file until this computer is on them, so Hub lists
/// each with Sign in: a line each, its fingerprint, host id, name and addresses, tab-separated.
pub struct Left {
    path: std::path::PathBuf,
}

impl Left {
    /// The app's own, beside its other settings; a test's own, in a test.
    pub fn here() -> Self {
        let dir = if cfg!(test) {
            std::env::temp_dir().join(format!("herder-gtk-test-{}", std::process::id()))
        } else {
            glib::user_config_dir().join("herder-gtk")
        };
        Self::at(dir.join("unsigned"))
    }

    pub fn at(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    /// Forgets every machine kept.
    #[cfg(test)]
    pub fn forget(&self) {
        // None kept is already forgotten.
        let _ = std::fs::remove_file(&self.path);
    }

    /// The machines kept, the first left first.
    pub fn load(&self) -> Vec<FleetMachine> {
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        text.lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let fingerprint = fields.next().filter(|f| !f.is_empty())?.to_owned();
                let host_id = fields.next().filter(|id| !id.is_empty()).map(HostId::new);
                let name = fields
                    .next()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                let hosts: Vec<String> = fields
                    .next()
                    .unwrap_or_default()
                    .split(' ')
                    .filter(|host| !host.is_empty())
                    .map(str::to_owned)
                    .collect();
                (!hosts.is_empty()).then(|| FleetMachine {
                    name,
                    host_id,
                    ..FleetMachine::at(hosts, fingerprint)
                })
            })
            .collect()
    }

    /// Keeps `machines` too, and forgets those by the fingerprints `signed_in`, which this
    /// computer is on now. A sign-in pass is not kept: it is short-lived.
    pub fn keep(&self, machines: &[FleetMachine], signed_in: &[String]) {
        let mut kept = self.load();
        for machine in machines {
            if !kept.iter().any(|k| k.fingerprint == machine.fingerprint) {
                kept.push(machine.clone());
            }
        }
        kept.retain(|machine| !signed_in.contains(&machine.fingerprint));
        let clean = |text: &str| text.replace(['\t', '\n', '\r'], " ");
        let text: String = kept
            .iter()
            .map(|machine| {
                format!(
                    "{}\t{}\t{}\t{}\n",
                    clean(&machine.fingerprint),
                    machine
                        .host_id
                        .as_ref()
                        .map(|id| clean(id.as_str()))
                        .unwrap_or_default(),
                    clean(machine.name.as_deref().unwrap_or_default()),
                    clean(&machine.hosts.join(" ")),
                )
            })
            .collect();
        let written = if text.is_empty() {
            match std::fs::remove_file(&self.path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        } else {
            self.path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&self.path, text))
        };
        if let Err(err) = written {
            glib::g_warning!("herder", "keeping the machines left to sign in to: {err}");
        }
    }
}

/// Why signing in to `machine` failed, in one line, as its row on Hub says it.
pub fn failure_line(machine: &FleetMachine, why: &Failed) -> String {
    let cause = match why {
        Failed::Unreachable(reason) => Some(cause(machine, reason, false)),
        Failed::Other(_) => None,
    };
    machine_line(machine, why, cause)
}

/// Why signing in to a machine failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Failed {
    /// No address of it answered: how each route failed, as client-core says it
    /// ("10.0.4.2:7447: timed out; hub://h1: …").
    Unreachable(String),
    /// Anything else, in words.
    Other(String),
}

/// How far an address reaches.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Reach {
    /// Tailscale's 100.64.0.0/10, fd7a:115c:a1e0::/48 or `*.ts.net`.
    Tailscale,
    /// A private range, or a name only a local network resolves.
    Home,
    Anywhere,
}

/// Why a machine of a link can't be reached, from how its routes failed, not guessed from the
/// address it shows.
#[derive(Clone, Debug, PartialEq)]
enum Cause {
    /// It is linked to a hub, the route away from home, and the hub could not reach it: why,
    /// as the hub said.
    ThroughHub(Option<String>),
    /// It is linked to a hub, and the hub itself could not be reached.
    HubDown,
    /// It is linked to a hub this computer is not signed in to yet.
    SignInToHub,
    /// Its only addresses are Tailscale's.
    Tailscale,
    /// It is on a home network this computer is not on.
    Home,
    Anywhere,
}

/// Why `machine` can't be reached: `reason` is client-core's, each route's address with how
/// it failed; `hub_down` whether the link's hub could not be reached either.
fn cause(machine: &FleetMachine, reason: &str, hub_down: bool) -> Cause {
    if let Some(hub) = machine.hosts.iter().find(|host| host.starts_with("hub://")) {
        let why = route_reason(hub, reason);
        if hub_down {
            return Cause::HubDown;
        }
        if why
            .as_deref()
            .is_some_and(|why| why.contains("not signed in to the hub"))
        {
            return Cause::SignInToHub;
        }
        return Cause::ThroughHub(why);
    }
    let reaches: Vec<Reach> = machine.hosts.iter().map(|host| reach(host)).collect();
    if !reaches.is_empty() && reaches.iter().all(|reach| *reach == Reach::Tailscale) {
        Cause::Tailscale
    } else if reaches.contains(&Reach::Home) {
        Cause::Home
    } else {
        Cause::Anywhere
    }
}

/// How the route to `address` failed, in client-core's `reason`, where each route's failure
/// follows its address and the next one follows "; ".
pub(crate) fn route_reason(address: &str, reason: &str) -> Option<String> {
    static NEXT: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"; (\[[0-9a-fA-F:]+\]|[A-Za-z0-9.+-]+://|[A-Za-z0-9.-]+:[0-9]+)").ok()
    });
    let start = reason.find(&format!("{address}: "))? + address.len() + 2;
    let rest = &reason[start..];
    let end = NEXT
        .as_ref()
        .and_then(|next| next.find(rest))
        .map_or(rest.len(), |found| found.start());
    let why = rest[..end].trim();
    (!why.is_empty()).then(|| why.to_owned())
}

/// How far `host`, an address of a machine, reaches.
fn reach(host: &str) -> Reach {
    let host = host.split_once("://").map_or(host, |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    }
    .to_lowercase();
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            let [a, b, ..] = ip.octets();
            if a == 100 && (64..128).contains(&b) {
                Reach::Tailscale
            } else if ip.is_private() || ip.is_loopback() || ip.is_link_local() {
                Reach::Home
            } else {
                Reach::Anywhere
            }
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            if ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0] {
                Reach::Tailscale
            } else if ip.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80 {
                Reach::Home
            } else {
                Reach::Anywhere
            }
        }
        Err(_) if host.ends_with(".ts.net") => Reach::Tailscale,
        Err(_)
            if !host.contains('.')
                || [".local", ".lan", ".home", ".internal", ".home.arpa"]
                    .iter()
                    .any(|end| host.ends_with(end)) =>
        {
            Reach::Home
        }
        Err(_) => Reach::Anywhere,
    }
}

/// What is left once each of `total` machines was tried, in one line; `None` when none
/// failed. When none answered, one line says why for all of them: the router's VPN, when
/// `tunnelled`, this computer holding a WireGuard config every machine was tried through;
/// else each that failed says why, by the address it was tried at.
fn left_line(failed: &[(FleetMachine, Failed)], total: usize, tunnelled: bool) -> Option<String> {
    if failed.is_empty() {
        return None;
    }
    // The link's hub could not be reached: the machines behind it can't be either.
    let hub_down = failed
        .iter()
        .any(|(m, why)| m.pass.is_some() && matches!(why, Failed::Unreachable(_)));
    let causes: Vec<Option<Cause>> = failed
        .iter()
        .map(|(machine, why)| match why {
            Failed::Unreachable(reason) => Some(cause(machine, reason, hub_down)),
            Failed::Other(_) => None,
        })
        .collect();
    if failed.len() == total && causes.iter().all(Option::is_some) {
        if tunnelled {
            return Some(
                "WireGuard is on but your router didn’t answer: check the VPN on your router."
                    .to_owned(),
            );
        }
        let what = if failed.iter().any(|(m, _)| m.pass.is_some()) {
            "your hub or machines"
        } else if total == 1 {
            "your machine"
        } else {
            "your machines"
        };
        let they = if total == 1 { "it’s" } else { "they’re" };
        // Tailscale only where it is the only way to every one of them.
        if causes.iter().all(|cause| *cause == Some(Cause::Tailscale)) {
            return Some(format!(
                "This computer can’t reach {what}. Turn on Tailscale."
            ));
        }
        return Some(format!(
            "This computer can’t reach {what}. Join the Wi-Fi {they} on, or import your \
             router’s WireGuard config."
        ));
    }
    let lines: Vec<String> = failed
        .iter()
        .zip(causes)
        .map(|((machine, why), cause)| machine_line(machine, why, cause))
        .collect();
    Some(lines.join("\n"))
}

/// What went wrong signing in to `machine`, and what to do, in one line.
fn machine_line(machine: &FleetMachine, why: &Failed, cause: Option<Cause>) -> String {
    let name = machine
        .name
        .clone()
        .filter(|name| !name.is_empty())
        .or_else(|| machine.hosts.first().cloned())
        .unwrap_or_default();
    match (why, cause) {
        (Failed::Other(why), _) | (Failed::Unreachable(why), None) => {
            format!("{name}: {why}")
        }
        (Failed::Unreachable(_), Some(cause)) => match cause {
            Cause::ThroughHub(why) => format!(
                "Can’t reach {name} through your hub: {}. Check that it’s on and \
                         linked to your hub.",
                why.as_deref().unwrap_or("the hub couldn’t reach it")
            ),
            Cause::HubDown => {
                format!("Can’t reach {name} through your hub: the hub itself can’t be reached.")
            }
            Cause::SignInToHub => {
                format!("Can’t reach {name} through your hub: sign in to your hub first.")
            }
            // Said as its route failed, never guessed from the address.
            Cause::Tailscale => format!(
                "Can’t reach {name}: {}. Its only addresses are Tailscale’s: check Tailscale \
                 is on.",
                shown_reason(machine, why)
            ),
            Cause::Home => format!(
                "Can’t reach {name}: {}. Join its Wi-Fi, or import your router’s WireGuard \
                 config.",
                shown_reason(machine, why)
            ),
            Cause::Anywhere => format!("Can’t reach {name}: {}.", shown_reason(machine, why)),
        },
    }
}

/// How the route to the address `machine` shows failed, as client-core said it in `why`:
/// "timed out"; all of it when that route is not named.
fn shown_reason(machine: &FleetMachine, why: &Failed) -> String {
    let (Failed::Unreachable(reason) | Failed::Other(reason)) = why;
    machine
        .hosts
        .iter()
        .find(|host| !host.starts_with("hub://"))
        .and_then(|host| route_reason(host, reason))
        .unwrap_or_else(|| reason.clone())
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
/// A fleet link's machines come once each, by certificate or host id, or by name at the same
/// address, the hub first, without this computer's old self.
pub fn targets(link: &str, address: &str, fingerprint: &str) -> Result<Vec<FleetMachine>, String> {
    let here = glib::host_name();
    targets_here(link, address, fingerprint, &here)
}

/// [`targets`], on a computer named `here`: a machine of the link by that name is its old self,
/// from before it was set up again, and is left out.
///
/// A link carries a machine's host id only when a hub relays to it, so a machine set up again
/// under a new certificate is told apart from its old self by name and address. An older
/// sharer lists both, in the order it added them: the later one stays.
fn targets_here(
    link: &str,
    address: &str,
    fingerprint: &str,
    here: &str,
) -> Result<Vec<FleetMachine>, String> {
    let link = link.trim();
    if !link.is_empty() {
        if let Ok(fleet) = FleetLink::from_str(link) {
            let mut seen = std::collections::HashSet::new();
            let unique: Vec<FleetMachine> = fleet
                .machines
                .into_iter()
                .filter(|machine| {
                    let fresh = seen.insert(machine.fingerprint.clone());
                    fresh
                        && machine
                            .host_id
                            .as_ref()
                            .is_none_or(|id| seen.insert(format!("host:{id}")))
                })
                .collect();
            let mut places = std::collections::HashSet::new();
            let mut placed: Vec<FleetMachine> = unique
                .into_iter()
                .rev()
                .filter(|machine| place(machine).is_none_or(|place| places.insert(place)))
                .collect();
            placed.reverse();
            let here = plain_name(here);
            let (hubs, rest): (Vec<_>, Vec<_>) = placed
                .into_iter()
                .filter(|machine| {
                    machine
                        .name
                        .as_deref()
                        .is_none_or(|name| here.is_empty() || plain_name(name) != here)
                })
                .partition(|machine| machine.pass.is_some());
            return Ok(hubs.into_iter().chain(rest).collect());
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

/// A machine's name and the address it shows, lowercased: `None` without a name.
fn place(machine: &FleetMachine) -> Option<String> {
    let name = machine.name.as_deref().filter(|name| !name.is_empty())?;
    let host = machine
        .hosts
        .iter()
        .find(|host| !host.starts_with("hub://"))
        .or(machine.hosts.first())
        .map(|host| host.to_lowercase())
        .unwrap_or_default();
    Some(format!("{}@{host}", plain_name(name)))
}

/// `name` lowercased, its letters and digits only, without `.local`: `MacBook-Air.local` and
/// `MacBookAir` are one name, as a host name and a daemon's machine name may write it.
fn plain_name(name: &str) -> String {
    let name = name.to_lowercase();
    let name = name.strip_suffix(".local").unwrap_or(&name);
    name.chars().filter(|c| c.is_alphanumeric()).collect()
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
    // Every hub says so, the same way, whether it lists machines yet or not.
    if crate::hub::is_hub(machine) {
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

    fn machine(name: &str, host: &str, fingerprint: &str) -> FleetMachine {
        FleetMachine {
            name: Some(name.to_owned()),
            ..FleetMachine::at(vec![host.to_owned()], fingerprint.repeat(64))
        }
    }

    /// What signing in left is kept until this computer is on it, with its name, host id
    /// and every address, and without its pass.
    #[test]
    fn the_machines_left_are_kept_until_signed_in() {
        let dir = tempfile::tempdir().expect("a dir");
        let left = Left::at(dir.path().join("herder-gtk").join("unsigned"));
        assert!(left.load().is_empty());
        let mut coingate = machine("coin\tgate", "10.9.0.2:7447", "c");
        coingate.hosts.push("hub://hub-1".to_owned());
        coingate.host_id = Some(HostId::new("coingate"));
        let devbox = machine("devbox", "10.0.4.3:7447", "d");
        left.keep(&[coingate.clone(), devbox.clone()], &[]);
        left.keep(std::slice::from_ref(&devbox), &[]);
        coingate.name = Some("coin gate".to_owned());
        assert_eq!(left.load(), [coingate.clone(), devbox.clone()]);
        left.keep(&[], std::slice::from_ref(&devbox.fingerprint));
        assert_eq!(left.load(), [coingate.clone()]);
        left.keep(&[], std::slice::from_ref(&coingate.fingerprint));
        assert!(left.load().is_empty());
        assert!(!dir.path().join("herder-gtk").join("unsigned").exists());
    }

    /// A machine that failed only as this computer was not on the hub yet is tried again
    /// through the hub, once another of the try was signed in to; with none signed in to, no
    /// hub was, and none is.
    #[test]
    fn a_machine_behind_the_hub_is_tried_again_once_on_the_hub() {
        let mut coingate = machine("coingate", "10.9.0.2:7447", "c");
        coingate.hosts.push("hub://hub-1".to_owned());
        let not_on_hub = Failed::Unreachable(
            "10.9.0.2:7447: timed out; hub://hub-1: this device is not signed in to the hub \
             hub-1, which this machine is reached through: sign in to your hub first"
                .to_owned(),
        );
        let away = machine("away", "10.0.4.9:7447", "e");
        let timed_out = Failed::Unreachable("10.0.4.9:7447: timed out".to_owned());
        let failed = [(coingate.clone(), not_on_hub), (away, timed_out)];
        assert_eq!(behind_hub(&failed, 3), [coingate]);
        assert!(behind_hub(&failed, 2).is_empty());
    }

    /// One machine's failure, as its row on Hub says it.
    #[test]
    fn a_failure_is_said_in_one_line_for_its_row() {
        let mut coingate = machine("coingate", "10.9.0.2:7447", "c");
        coingate.hosts.push("hub://hub-1".to_owned());
        let failed = Failed::Unreachable(
            "10.9.0.2:7447: timed out; hub://hub-1: this device is not signed in to the hub \
             hub-1, which this machine is reached through: sign in to your hub first"
                .to_owned(),
        );
        assert_eq!(
            failure_line(&coingate, &failed),
            "Can’t reach coingate through your hub: sign in to your hub first."
        );
        assert_eq!(
            failure_line(&coingate, &Failed::Other("refused".to_owned())),
            "coingate: refused"
        );
    }

    /// A fleet link lists each machine once, the hub first, however the sharer listed them.
    #[test]
    fn a_fleet_link_signs_in_to_each_machine_once_the_hub_first() {
        let draugelis = machine("draugelis", "192.168.1.147:7447", "a");
        let mut hub = machine("hub", "172.20.40.200:7447", "b");
        hub.pass = Some(herder_protocol::SignInPass {
            wireguard: None,
            relay: Some(herder_protocol::RelayGrant {
                url: "https://relay.example.workers.dev".to_owned(),
                token: "t".to_owned(),
                expires_at: "2096-10-02T07:06:40Z".parse().expect("a time"),
            }),
        });
        let mut behind = machine("behind", "10.0.0.2:7447", "c");
        behind.host_id = Some(HostId::new("h-behind"));
        let mut again = machine("behind", "10.0.0.3:7447", "d");
        again.host_id = Some(HostId::new("h-behind"));
        let link = FleetLink {
            person: herder_client_core::FleetPerson {
                name: "Robin".to_owned(),
                passkeys: vec!["cHJvYmU".to_owned()],
            },
            machines: vec![draugelis.clone(), hub.clone(), draugelis, behind, again],
        };
        let names: Vec<_> = targets(&link.to_string(), "", "")
            .expect("a link")
            .into_iter()
            .filter_map(|machine| machine.name)
            .collect();
        assert_eq!(names, ["hub", "draugelis", "behind"]);
    }

    /// Why a machine can't be reached goes by how its routes failed; when none answered, one
    /// line says so for all, naming Tailscale only where it is the only way.
    #[test]
    fn says_why_by_the_routes_and_once_when_none_answered() {
        let tailnet = machine("box", "100.124.135.114:7447", "a");
        let home = machine("draugelis", "192.168.1.147:7447", "b");
        let public = machine("vps", "203.0.113.5:7447", "c");
        let unreachable = |m: &FleetMachine| (m.clone(), Failed::Unreachable("timed out".into()));
        assert_eq!(left_line(&[], 2, false), None);
        assert_eq!(
            left_line(&[unreachable(&tailnet), unreachable(&home)], 2, false).as_deref(),
            Some(
                "This computer can’t reach your machines. Join the Wi-Fi they’re on, or import \
                 your router’s WireGuard config."
            )
        );
        assert_eq!(
            left_line(&[unreachable(&tailnet)], 1, false).as_deref(),
            Some("This computer can’t reach your machine. Turn on Tailscale.")
        );
        assert_eq!(
            left_line(
                &[
                    unreachable(&tailnet),
                    unreachable(&home),
                    unreachable(&public)
                ],
                4,
                false
            )
            .as_deref(),
            Some(
                "Can’t reach box: timed out. Its only addresses are Tailscale’s: check \
                 Tailscale is on.\n\
                 Can’t reach draugelis: timed out. Join its Wi-Fi, or import your router’s \
                 WireGuard config.\n\
                 Can’t reach vps: timed out."
            )
        );
        assert_eq!(reach("[fd7a:115c:a1e0::1]:7447"), Reach::Tailscale);
        assert_eq!(reach("devbox.local:7447"), Reach::Home);
    }

    /// A machine linked to the hub is reached through the hub away from home: it says why the
    /// hub could not reach it, or that the hub itself can't be reached, never Tailscale for an
    /// address of its own.
    #[test]
    fn a_machine_behind_the_hub_says_why_the_hub_could_not_reach_it() {
        let mut boxed = machine("box", "100.124.135.114:7447", "a");
        boxed.hosts.push("hub://h-hub".to_owned());
        let failed = Failed::Unreachable(
            "100.124.135.114:7447: no answer in 5s; hub://h-hub: box is not connected to the hub"
                .into(),
        );
        assert_eq!(
            left_line(&[(boxed.clone(), failed)], 2, false).as_deref(),
            Some(
                "Can’t reach box through your hub: box is not connected to the hub. Check that \
                 it’s on and linked to your hub."
            )
        );
        let mut hub = machine("hub", "172.20.40.200:7447", "b");
        hub.pass = Some(herder_protocol::SignInPass {
            wireguard: None,
            relay: None,
        });
        let timed_out = |m: &FleetMachine| (m.clone(), Failed::Unreachable("timed out".into()));
        assert_eq!(
            left_line(&[timed_out(&hub), timed_out(&boxed)], 3, false).as_deref(),
            Some(
                "Can’t reach hub: timed out. Join its Wi-Fi, or import your router’s \
                 WireGuard config.\n\
                 Can’t reach box through your hub: the hub itself can’t be reached."
            )
        );
        assert_eq!(
            cause(
                &boxed,
                "hub://h-hub: this device is not signed in to the hub h-hub",
                false
            ),
            Cause::SignInToHub
        );
        assert_eq!(
            route_reason(
                "hub://h-hub",
                "10.0.4.1:7447: refused; hub://h-hub: offline: try later; \
                 wg://home/10.0.4.1:7447: no handshake"
            )
            .as_deref(),
            Some("offline: try later")
        );
    }

    /// With a WireGuard config imported, the line says the router didn't answer, not which
    /// Wi-Fi to join.
    #[test]
    fn with_wireguard_the_line_says_the_router_did_not_answer() {
        let home = machine("draugelis", "192.168.1.147:7447", "b");
        assert_eq!(
            left_line(&[(home, Failed::Unreachable("timed out".into()))], 1, true).as_deref(),
            Some("WireGuard is on but your router didn’t answer: check the VPN on your router.")
        );
    }

    /// An older sharer lists a machine set up again twice, under two certificates and no host
    /// id: the later one stays. This computer's old self, by any way of writing its name, is
    /// left out.
    #[test]
    fn a_machine_listed_again_at_its_address_and_the_old_self_are_left_out() {
        let vault = machine("herder-vault-0", "172.20.40.200:7447", "a");
        let old = machine("draugelis", "192.168.1.147:7447", "b");
        let new = machine("Draugelis", "192.168.1.147:7447", "c");
        let old_self = machine("MacBookAir", "172.20.10.138:7447", "d");
        let link = FleetLink {
            person: herder_client_core::FleetPerson {
                name: "Robin".to_owned(),
                passkeys: vec!["cHJvYmU".to_owned()],
            },
            machines: vec![vault, old, old_self, new],
        };
        let kept: Vec<_> = targets_here(&link.to_string(), "", "", "MacBook-Air.local")
            .expect("a link")
            .into_iter()
            .map(|machine| machine.fingerprint)
            .collect();
        assert_eq!(kept, ["a".repeat(64), "c".repeat(64)]);
    }
}
