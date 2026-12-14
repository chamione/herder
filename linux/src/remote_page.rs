//! Remote access, as the Mac app's `RemoteAccessPage`: one page that says how the fleet is
//! reached from outside home in a sentence, then each machine and its routes to rank or pin,
//! then every way in as a row with its state in a few words, opening on its facts, controls and
//! how to set it up. Hub shows the same reach as a row that opens the page. Forms the Mac shows
//! inline open as dialogs here, so the page redraws as machines change without losing what is
//! typed.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use herder_client_core::{ConnectionState, GatewayState, Machine, RouteChoice};
use herder_protocol::{
    CloudflareSettings, CommandBody, CommandResult, HostId, Role, SecretRef, SecretValue,
    Timestamp, WireGuardSettings,
};

use crate::design::{self, DestructiveAction, Kind, Scope, Tone};
use crate::hub::{Remote, is_hub};
use crate::machines::MachineOps;
use crate::remote::{
    self, DEFAULT_PORT, Interface, MachineRoutes, Options, Reach, Sightings, State, TOKEN_NAME,
    TOKEN_SET, Tunnel, Way, headers_summary, joined, takes_headers,
};
use crate::session_view::Sender;

/// What the page and Hub's card read a hub's reach from, and remember between them: the names
/// looked up, and what was seen working from outside.
#[derive(Clone, Default)]
pub struct Reader {
    state: Rc<RefCell<ReaderState>>,
}

#[derive(Default)]
struct ReaderState {
    resolved: HashMap<String, Vec<String>>,
    looking_up: HashSet<String>,
    sightings: Sightings,
    /// Run when a name lookup comes back.
    changed: Option<Rc<dyn Fn()>>,
}

impl Reader {
    /// Keeps what is seen working in `sightings`, such as a file of the app's.
    pub fn set_sightings(&self, sightings: Sightings) {
        self.state.borrow_mut().sightings = sightings;
    }

    pub fn set_changed(&self, changed: Rc<dyn Fn()>) {
        self.state.borrow_mut().changed = Some(changed);
    }

    /// The fleet's reach through `hub`: what it said of its remote access, this device's
    /// WireGuard configs and interfaces, and what was seen before. Looks the hub's public
    /// name up the first time, and remembers what works now.
    pub fn reach(
        &self,
        machines: &[Machine],
        hub: Option<&HostId>,
        said: Option<&Remote>,
        ops: Option<&Rc<dyn MachineOps>>,
    ) -> Reach {
        let picked = hub.and_then(|hub| machines.iter().find(|m| &m.host_id == hub));
        let mut options = Options {
            hub: picked.map(|m| m.host_id.clone()),
            owner: picked.is_some_and(|m| m.role == Some(Role::Owner)),
            offline: picked.is_some_and(|m| m.connection != ConnectionState::Connected),
            tunnels: ops
                .map(|ops| ops.wireguard_tunnels().iter().map(Tunnel::of).collect())
                .unwrap_or_default(),
            gateway: ops.map(|ops| ops.gateway()).unwrap_or_default(),
            ..Options::default()
        };
        match said {
            Some(Remote::Answered(offer)) => options.read(offer),
            Some(Remote::Failed(why)) => options.problem = Some(why.clone()),
            _ => {}
        }
        let now = Timestamp::now();
        let reach = {
            let state = self.state.borrow();
            Reach::new(
                machines,
                hub,
                &state.resolved,
                &Interface::current(),
                &state.sightings,
                options,
                now,
            )
        };
        self.state
            .borrow_mut()
            .sightings
            .record(&reach.sightings, now);
        if let Some(name) = reach.hub.lookup() {
            self.look_up(name);
        }
        reach
    }

    fn look_up(&self, name: String) {
        {
            let mut state = self.state.borrow_mut();
            if state.resolved.contains_key(&name) || !state.looking_up.insert(name.clone()) {
                return;
            }
        }
        let reader = self.clone();
        gio::Resolver::default().lookup_by_name_async(
            &name.clone(),
            gio::Cancellable::NONE,
            move |found| {
                let addresses = found
                    .map(|found| found.iter().map(|ip| ip.to_str().to_string()).collect())
                    .unwrap_or_default();
                let changed = {
                    let mut state = reader.state.borrow_mut();
                    state.looking_up.remove(&name);
                    state.resolved.insert(name, addresses);
                    state.changed.clone()
                };
                if let Some(changed) = changed {
                    changed();
                }
            },
        );
    }
}

/// Sends a remote access command to a hub.
pub type Ask = Rc<dyn Fn(&HostId, CommandBody)>;

/// What the page does, beyond the client: Hub asks its hubs and keeps their answers.
#[derive(Clone)]
pub struct Actions {
    pub ops: Option<Rc<dyn MachineOps>>,
    pub sender: Option<Sender>,
    /// Sends a remote access command to the hub, keeping its answer.
    pub ask: Ask,
    pub open_machine: Rc<dyn Fn(&HostId)>,
    /// Draws again after a change only this device knows of, such as a config imported.
    pub changed: Rc<dyn Fn()>,
}

/// "Remote access", or with several hubs "Remote access · draugelis".
pub fn title(machines: &[Machine], hub: Option<&HostId>) -> String {
    let hubs: Vec<&Machine> = machines.iter().filter(|m| is_hub(m)).collect();
    match hubs.iter().find(|m| Some(&m.host_id) == hub) {
        Some(named) if hubs.len() > 1 => format!("Remote access · {}", named.name),
        _ => "Remote access".to_owned(),
    }
}

/// One way to set a route up: its name and a few numbered steps, in Markdown.
pub struct SetupOption {
    pub title: &'static str,
    pub steps: Vec<String>,
}

fn first_a_hub() -> SetupOption {
    SetupOption {
        title: "First, a hub",
        steps: vec![
            "Add one with **Add a machine › Kubernetes**, or turn a machine that is always on \
             into one."
                .to_owned(),
        ],
    }
}

/// "**Public addresses** on herder-hub-0’s page".
fn addresses_on(reach: &Reach) -> String {
    format!(
        "**Public addresses** on {}’s page",
        reach.hub.name.as_deref().unwrap_or("the hub")
    )
}

fn own_vpn_steps(reach: &Reach) -> Vec<SetupOption> {
    let subnets = if reach.home_subnets.is_empty() {
        String::new()
    } else {
        format!(" (`{}`)", reach.home_subnets.join(", "))
    };
    vec![SetupOption {
        title: "Import your WireGuard server’s config",
        steps: vec![
            "On your WireGuard server, add a client for this device: on a UniFi gateway, \
             **Settings › VPN › VPN Server**; on any other, the peer config it exports."
                .to_owned(),
            // The button as it reads above the steps.
            format!(
                "Click **{}**, then **Choose file…** for its `.conf`, or paste the config’s text.",
                if reach.options.imported().is_empty() {
                    "Import WireGuard config…"
                } else {
                    "Import another…"
                }
            ),
            format!(
                "That’s all: when your machines’ home addresses{subnets} don’t answer directly, \
                 herder reaches them through it. Only herder’s connections use it, so another \
                 VPN here stays on."
            ),
        ],
    }]
}

fn hub_wireguard_steps(reach: &Reach) -> Vec<SetupOption> {
    let name = reach.hub.name.as_deref().unwrap_or("the hub");
    let port = reach.options.wireguard_port.unwrap_or(DEFAULT_PORT);
    vec![SetupOption {
        title: "Turn it on",
        steps: vec![
            "An owner enters your router’s public name or IP (a dynamic DNS name is fine) and \
             the port, then **Turn On**."
                .to_owned(),
            format!(
                "On your router, forward UDP port `{port}` to {name}. A hub in Kubernetes has it \
                 on its Service already."
            ),
            "Each device signed in to the hub joins it on its own, on its next connection."
                .to_owned(),
        ],
    }]
}

fn cloudflare_steps() -> Vec<SetupOption> {
    vec![SetupOption {
        title: "Set up by the hub",
        steps: vec![
            "In Cloudflare, **My Profile › API Tokens**, create a token with Workers \
                 Scripts, Cloudflare Tunnel and DNS edit."
                .to_owned(),
            "**Set Up…** above with your account ID and the token. Give a hostname on your \
                 zone for a tunnel, or turn on **Relay** for no public IP and no domain."
                .to_owned(),
            "Every device picks the new address up when it next connects.".to_owned(),
        ],
    }]
}

fn front_door_steps(reach: &Reach) -> Vec<SetupOption> {
    let host = reach
        .hub
        .address
        .as_deref()
        .filter(|address| takes_headers(address))
        .map_or("hub.example.com".to_owned(), remote::host_of);
    vec![SetupOption {
        title: "Cloudflare Access",
        steps: vec![
            format!(
                "In Zero Trust, **Access › Applications › Add an application › Self-hosted**, \
                 for `{host}`."
            ),
            "Add a policy that **Allow**s the people who may sign in: their emails, a domain or \
             a group."
                .to_owned(),
            "On each device, **Sign in…** shows here once the login asks for it.".to_owned(),
        ],
    }]
}

fn tailscale_steps() -> Vec<SetupOption> {
    vec![SetupOption {
        title: "Tailscale",
        steps: vec![
            "Install Tailscale on each machine and on this device, signed in to the same \
             tailnet."
                .to_owned(),
            "A machine that listens on every interface lists its Tailscale address by itself. \
             Otherwise add `name.tailnet.ts.net:7447` under its addresses."
                .to_owned(),
        ],
    }]
}

fn direct_steps(reach: &Reach) -> Vec<SetupOption> {
    let name = reach.hub.name.as_deref().unwrap_or("the hub");
    vec![
        SetupOption {
            title: "Port forward",
            steps: vec![
                format!(
                    "On your router, forward a TCP port to {name}’s port: 7448 for a hub \
                     `herder hub install` set up."
                ),
                format!(
                    "Give it a fixed public IP or a dynamic DNS name, and add it as \
                     `home.example.net:7448` under {}.",
                    addresses_on(reach)
                ),
            ],
        },
        SetupOption {
            title: "Reverse proxy",
            steps: vec![
                format!(
                    "Pass TCP through to {name} without ending TLS (an nginx `stream` block, \
                     HAProxy in `mode tcp`, a LoadBalancer Service)."
                ),
                format!("Add the proxy’s `host:port` under {}.", addresses_on(reach)),
            ],
        },
        SetupOption {
            title: "Your own Cloudflare Tunnel",
            steps: vec![
                format!(
                    "Give {name} a tunnel listener: `tunnel = \"127.0.0.1:7448\"` in its \
                     `daemon.toml`, then restart it."
                ),
                "Run `cloudflared tunnel create hub` and `cloudflared tunnel route dns hub \
                 hub.example.com`, its ingress pointed at `http://127.0.0.1:7448`."
                    .to_owned(),
                format!(
                    "Add `https://hub.example.com` under {}.",
                    addresses_on(reach)
                ),
            ],
        },
    ]
}

/// How to set `way` up, a hub first when it needs one and there is none.
pub fn steps(way: Way, reach: &Reach) -> Vec<SetupOption> {
    let mut options = match way {
        Way::PublicAddress => direct_steps(reach),
        Way::Tailscale => tailscale_steps(),
        Way::VpnApp => Vec::new(),
        Way::OwnVpn => own_vpn_steps(reach),
        Way::HubWireGuard => hub_wireguard_steps(reach),
        Way::Cloudflare => cloudflare_steps(),
        Way::FrontDoor => front_door_steps(reach),
    };
    if way.needs_hub() && reach.hub.name.is_none() {
        options.insert(0, first_a_hub());
    }
    options
}

/// A step's Markdown as Pango markup: `**bold**` and `` `code` ``.
pub fn markup(step: &str) -> String {
    let escaped = glib::markup_escape_text(step).to_string();
    let mut out = String::new();
    let (mut bold, mut code) = (false, false);
    let mut rest = escaped.as_str();
    while !rest.is_empty() {
        if !code && let Some(after) = rest.strip_prefix("**") {
            out.push_str(if bold { "</b>" } else { "<b>" });
            bold = !bold;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('`') {
            out.push_str(if code { "</tt>" } else { "<tt>" });
            code = !code;
            rest = after;
        } else {
            let mut chars = rest.chars();
            if let Some(c) = chars.next() {
                out.push(c);
            }
            rest = chars.as_str();
        }
    }
    out
}

/// A route's state as a small mark: a green dot when it works, a dashed ring when set up and
/// unseen, a ring when not set up, a grey dot when idle, an amber triangle only when it
/// cannot work. Never red: a route not set up is a choice.
pub fn mark(state: State) -> gtk::Widget {
    if state == State::WontWork {
        let image = gtk::Image::from_icon_name("dialog-warning-symbolic");
        image.set_pixel_size(10);
        image.add_css_class("state-attention");
        image.set_valign(gtk::Align::Center);
        return image.upcast();
    }
    let dot = gtk::Box::builder()
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .build();
    dot.add_css_class("route-mark");
    dot.add_css_class(state.class());
    dot.upcast()
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

/// A label kept on one line, cut at its end: a value beside a title, a step's number.
fn unwrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let label = label(text, classes);
    label.set_wrap(false);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label
}

/// A row holding `child`, padded, inside a group's list.
pub fn boxed(child: &impl IsA<gtk::Widget>) -> adw::PreferencesRow {
    let row = adw::PreferencesRow::builder()
        .activatable(false)
        .child(child)
        .build();
    row.add_css_class("route-row");
    row
}

/// An open row's content as rows of its list: a row as itself, the widgets between rows
/// together in one padded row.
fn rows(parts: Vec<gtk::Widget>) -> Vec<adw::PreferencesRow> {
    let mut rows = Vec::new();
    let mut run: Option<gtk::Box> = None;
    for part in parts {
        match part.downcast::<adw::PreferencesRow>() {
            Ok(row) => {
                if let Some(run) = run.take() {
                    rows.push(boxed(&run));
                }
                rows.push(row);
            }
            Err(widget) => run
                .get_or_insert_with(|| gtk::Box::new(gtk::Orientation::Vertical, 12))
                .append(&widget),
        }
    }
    if let Some(run) = run {
        rows.push(boxed(&run));
    }
    rows
}

/// Buttons side by side, at the start of what they act on.
fn buttons(buttons: &[gtk::Button]) -> gtk::Box {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    for button in buttons {
        line.append(button);
    }
    line
}

/// Facts of an open way, a row each: its key, and its value in a dim label at the end; they
/// sit straight in the way's row, which is already a boxed list. An empty value reads "—".
fn key_values(rows: &[(&str, &str, bool)]) -> Vec<gtk::Widget> {
    rows.iter()
        .map(|(key, value, mono)| {
            let row = adw::ActionRow::builder()
                .title(*key)
                .use_markup(false)
                .build();
            let shown = if value.is_empty() { "—" } else { value };
            let value = label(
                shown,
                if *mono {
                    &["dim-label", "monospace"]
                } else {
                    &["dim-label"]
                },
            );
            value.set_wrap(false);
            value.set_selectable(true);
            // Selectable, but never where focus lands when a dialog opens.
            value.set_focusable(false);
            value.set_xalign(1.0);
            value.set_ellipsize(if *mono {
                gtk::pango::EllipsizeMode::Middle
            } else {
                gtk::pango::EllipsizeMode::End
            });
            row.add_suffix(&value);
            row.upcast()
        })
        .collect()
}

/// A form's text field, as libadwaita draws one: its label in the row until something is typed.
fn entry_row(title: &str, text: &str) -> adw::EntryRow {
    let row = adw::EntryRow::builder()
        .title(title)
        .use_markup(false)
        .build();
    row.set_text(text);
    row
}

/// A form's fields in a boxed list, `help` under its title.
fn fields(title: &str, help: &str, rows: &[&adw::PreferencesRow]) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(title)
        .description(help)
        .build();
    for row in rows {
        group.add(*row);
    }
    group
}

/// Hub's Remote access row: the hub's reach in a few words, what carries it under them;
/// named, the hub's name leads. It opens the page.
pub fn card(reach: &Reach, named: bool, open: Rc<dyn Fn()>) -> adw::ActionRow {
    let title = if named {
        format!(
            "{} · {}",
            reach.hub.name.as_deref().unwrap_or("Hub"),
            reach.headline()
        )
    } else {
        reach.headline()
    };
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(&title))
        .subtitle(glib::markup_escape_text(&reach.detail()))
        .activatable(true)
        .build();
    row.add_css_class("remote-card");
    row.add_prefix(&mark(reach.overall()));
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row.connect_activated(move |_| open());
    row
}

/// The open page: its hub and what it shows, kept across redraws.
// screen: remote-access
#[derive(Clone)]
pub struct RemotePage {
    root: gtk::Box,
    state: Rc<RefCell<PageState>>,
}

struct PageState {
    hub: Option<HostId>,
    reader: Reader,
    actions: Actions,
    machines: Vec<Machine>,
    said: Option<Remote>,
    /// What is drawn, as a key of its inputs.
    drawn: Option<String>,
    /// The way in open, one at a time.
    open: Option<Way>,
    machine_open: Option<HostId>,
    /// Each way's How to set it up, once opened.
    steps_open: HashSet<Way>,
    /// Each way's last error.
    errors: HashMap<&'static str, String>,
    /// The config Try It Now is reconnecting through.
    trying: Option<String>,
    signing_in: bool,
}

impl RemotePage {
    /// The page for `hub`; `None` with no hub.
    pub fn new(hub: Option<HostId>, reader: Reader, actions: Actions) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 24);
        root.add_css_class("remote-access");
        Self {
            root,
            state: Rc::new(RefCell::new(PageState {
                hub,
                reader,
                actions,
                machines: Vec::new(),
                said: None,
                drawn: None,
                open: None,
                machine_open: None,
                steps_open: HashSet::new(),
                errors: HashMap::new(),
                trying: None,
                signing_in: false,
            })),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub fn hub(&self) -> Option<HostId> {
        self.state.borrow().hub.clone()
    }

    /// Takes the machines and what the hub said, redrawing when what is drawn changed.
    pub fn show(&self, machines: &[Machine], said: Option<&Remote>) {
        {
            let mut state = self.state.borrow_mut();
            state.machines = machines.to_vec();
            state.said = said.cloned();
        }
        self.redraw(false);
    }

    fn redraw(&self, force: bool) {
        let (reach, routes) = {
            let state = self.state.borrow();
            let reach = state.reader.reach(
                &state.machines,
                state.hub.as_ref(),
                state.said.as_ref(),
                state.actions.ops.as_ref(),
            );
            let routes: Vec<MachineRoutes> = state
                .machines
                .iter()
                .map(|m| MachineRoutes::new(m, &state.machines))
                .collect();
            (reach, routes)
        };
        let key = {
            let state = self.state.borrow();
            let mut seen = reach.clone();
            seen.now = Timestamp::UNIX_EPOCH;
            format!(
                "{seen:?} {routes:?} {:?} {:?} {}",
                state.errors, state.trying, state.signing_in
            )
        };
        if !force && self.state.borrow().drawn.as_ref() == Some(&key) {
            return;
        }
        self.state.borrow_mut().drawn = Some(key);
        while let Some(child) = self.root.first_child() {
            self.root.remove(&child);
        }
        self.root.append(&self.status(&reach));
        if let Some(problem) = &reach.options.problem {
            self.root.append(&self.problem(&reach, problem));
        }
        if !routes.is_empty() {
            self.root.append(&self.machines(&routes));
        }
        self.root.append(&self.ways(&reach));
    }

    fn set_error(&self, way: &'static str, error: Option<String>) {
        {
            let mut state = self.state.borrow_mut();
            match error {
                Some(error) => state.errors.insert(way, error),
                None => state.errors.remove(way),
            };
        }
        self.redraw(false);
    }

    fn error(&self, way: &str) -> Option<gtk::Box> {
        let error = self.state.borrow().errors.get(way).cloned()?;
        Some(design::callout(Tone::Danger, &error, "", &[]))
    }

    fn actions(&self) -> Actions {
        self.state.borrow().actions.clone()
    }

    /// The fleet's reach in a sentence, and the page's one primary action while nothing
    /// reaches it from outside: importing a config of the user's own WireGuard server.
    fn status(&self, reach: &Reach) -> gtk::Box {
        let status = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        status.add_css_class("remote-status");
        status.append(&mark(reach.overall()));
        let summary = label(&reach.summary(), &["dim-label"]);
        summary.set_hexpand(true);
        status.append(&summary);
        // No way in is set up: the one thing to do is bring one.
        if !Way::ALL.iter().any(|way| way.set_up(reach)) {
            let import = design::button("Import WireGuard config…", Kind::Primary);
            import.set_valign(gtk::Align::Center);
            let page = self.clone();
            import.connect_clicked(move |button| page.import_config(button));
            status.append(&import);
        }
        status
    }

    /// What the hub runs could not be read: why, and Try Again.
    fn problem(&self, reach: &Reach, problem: &str) -> gtk::Box {
        let name = reach.hub.name.as_deref().unwrap_or("the hub");
        let again = design::button("Try again", Kind::Secondary);
        if let Some(hub) = reach.options.hub.clone() {
            let actions = self.actions();
            again.connect_clicked(move |_| (actions.ask)(&hub, CommandBody::GetRemoteAccess));
        }
        design::callout(
            Tone::Warning,
            &format!("Couldn’t read what {name} sets up"),
            &remote::explain(problem),
            &[again],
        )
    }

    /// Each machine and the route it is reached over now; open, its routes in the order they
    /// are tried, each to pin, turn off or move.
    fn machines(&self, routes: &[MachineRoutes]) -> gtk::Box {
        let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let group = design::group("Machines", None);
        for machine in routes {
            group.add(&self.machine_routes(machine));
        }
        section.append(&group);
        if let Some(error) = self.error("routes") {
            section.append(&error);
        }
        section
    }

    /// A machine's row: its route in use and round trip; open, its routes in the order they
    /// are tried, each to pin, disable or move.
    fn machine_routes(&self, machine: &MachineRoutes) -> adw::ExpanderRow {
        let row = adw::ExpanderRow::builder()
            .title(glib::markup_escape_text(&machine.name))
            .title_lines(1)
            .expanded(self.state.borrow().machine_open.as_ref() == Some(&machine.host_id))
            .build();
        row.add_css_class("machine-routes");
        row.add_prefix(&mark(if machine.route.is_some() {
            State::Working
        } else {
            State::NotSetUp
        }));
        row.add_suffix(&unwrapped(&machine.line(), &["dim-label", "numeric"]));
        let addresses: Vec<String> = machine.entries.iter().map(|e| e.address.clone()).collect();
        for (index, entry) in machine.entries.iter().enumerate() {
            let route = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&entry.name))
                .subtitle(glib::markup_escape_text(&entry.address))
                .build();
            route.add_css_class("route-entry");
            if entry.choice == RouteChoice::Disabled {
                route.add_css_class("dim-label");
            }
            route.add_prefix(&unwrapped(
                &(index + 1).to_string(),
                &["dim-label", "caption", "numeric"],
            ));
            if entry.in_use {
                route.add_suffix(&design::badge("In use", None, Tone::Success));
            }
            route.add_suffix(&self.route_menu(machine, &addresses, index, entry.choice));
            row.add_row(&route);
        }
        let page = self.clone();
        let host_id = machine.host_id.clone();
        row.connect_expanded_notify(move |row| {
            let mut state = page.state.borrow_mut();
            if row.is_expanded() {
                state.machine_open = Some(host_id.clone());
            } else if state.machine_open.as_ref() == Some(&host_id) {
                state.machine_open = None;
            }
        });
        row
    }

    /// A route's choice: Automatic, Use Only This or Don’t Use, then Try Earlier and Try
    /// Later.
    fn route_menu(
        &self,
        machine: &MachineRoutes,
        addresses: &[String],
        index: usize,
        choice: RouteChoice,
    ) -> gtk::MenuButton {
        let group = gio::SimpleActionGroup::new();
        let now = match choice {
            RouteChoice::Auto => "auto",
            RouteChoice::Pinned => "pinned",
            RouteChoice::Disabled => "disabled",
        };
        let pick = gio::SimpleAction::new_stateful(
            "choice",
            Some(glib::VariantTy::STRING),
            &now.to_variant(),
        );
        {
            let page = self.clone();
            let (host_id, address) = (machine.host_id.clone(), addresses[index].clone());
            pick.connect_activate(move |_, picked| {
                let choice = match picked.and_then(|p| p.get::<String>()).as_deref() {
                    Some("pinned") => RouteChoice::Pinned,
                    Some("disabled") => RouteChoice::Disabled,
                    _ => RouteChoice::Auto,
                };
                let Some(ops) = page.actions().ops else {
                    return;
                };
                let result = ops.set_route(host_id.clone(), address.clone(), choice);
                page.set_error("routes", result.err());
            });
        }
        group.add_action(&pick);
        for (name, by) in [("earlier", -1isize), ("later", 1)] {
            let action = gio::SimpleAction::new(name, None);
            action.set_enabled(if by < 0 {
                index > 0
            } else {
                index + 1 < addresses.len()
            });
            let page = self.clone();
            let host_id = machine.host_id.clone();
            let moved = remote::moving(addresses, index, by);
            action.connect_activate(move |_, _| {
                let Some(ops) = page.actions().ops else {
                    return;
                };
                let result = ops.set_addresses(host_id.clone(), moved.clone());
                page.set_error("routes", result.err());
            });
            group.add_action(&action);
        }
        let menu = gio::Menu::new();
        let choices = gio::Menu::new();
        for (title, value) in [
            ("Automatic", "auto"),
            ("Use only this", "pinned"),
            ("Don’t Use", "disabled"),
        ] {
            choices.append(Some(title), Some(&format!("route.choice::{value}")));
        }
        menu.append_section(None, &choices);
        let moves = gio::Menu::new();
        moves.append(Some("Try earlier"), Some("route.earlier"));
        moves.append(Some("Try later"), Some("route.later"));
        menu.append_section(None, &moves);
        let button = gtk::MenuButton::builder()
            .label(MachineRoutes::choice_label(choice))
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .tooltip_text("How this route is used")
            .build();
        button.add_css_class("flat");
        button.insert_action_group("route", Some(&group));
        button
    }

    /// Every way in, a row each with its state in a few words, the ones that need a look
    /// first; open, its facts, its controls and, until it works, how to set it up.
    fn ways(&self, reach: &Reach) -> gtk::Box {
        let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let group = design::group("Ways in", None);
        let open = self.state.borrow().open;
        let mut rows: Vec<(Way, adw::ExpanderRow)> = Vec::new();
        for way in Way::sorted(reach) {
            let row = adw::ExpanderRow::builder()
                .title(way.name())
                .title_lines(1)
                .expanded(open == Some(way))
                .build();
            row.add_css_class("way-in");
            row.set_widget_name(way.key());
            row.add_prefix(&mark(way.mark(reach)));
            row.add_suffix(&unwrapped(&way.value(reach), &["dim-label", "numeric"]));
            for part in self.detail(way, reach) {
                row.add_row(&part);
            }
            group.add(&row);
            rows.push((way, row));
        }
        // One open at a time.
        let rows = Rc::new(rows);
        for (way, row) in rows.iter() {
            let (page, rows, way) = (self.clone(), Rc::clone(&rows), *way);
            row.connect_expanded_notify(move |row| {
                if row.is_expanded() {
                    page.state.borrow_mut().open = Some(way);
                    for (other, row) in rows.iter() {
                        if *other != way {
                            row.set_expanded(false);
                        }
                    }
                } else if page.state.borrow().open == Some(way) {
                    page.state.borrow_mut().open = None;
                }
            });
        }
        section.append(&group);
        section
    }

    /// A way in, open: what it is while not set up, its facts and controls, then how to set
    /// it up until it works.
    fn detail(&self, way: Way, reach: &Reach) -> Vec<adw::PreferencesRow> {
        let mut detail: Vec<gtk::Widget> = Vec::new();
        if !way.set_up(reach) {
            detail.push(label(way.about(), &["dim-label"]).upcast());
        }
        detail.extend(self.facts(way, reach));
        if let Some(error) = self.error(way.key()) {
            detail.push(error.upcast());
        }
        let options = steps(way, reach);
        if way.state(reach) != State::Working && !options.is_empty() {
            detail.push(self.steps(way, &options).upcast());
        }
        rows(detail)
    }

    /// How to set a way in up, folded until asked for.
    fn steps(&self, way: Way, options: &[SetupOption]) -> gtk::Expander {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.set_margin_top(8);
        for option in options {
            content.append(&steps_of(option));
        }
        let expander = gtk::Expander::builder()
            .label("How to set it up")
            .expanded(self.state.borrow().steps_open.contains(&way))
            .child(&content)
            .build();
        expander.add_css_class("setup-steps");
        let page = self.clone();
        expander.connect_expanded_notify(move |expander| {
            let mut state = page.state.borrow_mut();
            if expander.is_expanded() {
                state.steps_open.insert(way);
            } else {
                state.steps_open.remove(&way);
            }
        });
        expander
    }

    /// A way's facts and controls.
    fn facts(&self, way: Way, reach: &Reach) -> Vec<gtk::Widget> {
        match way {
            Way::PublicAddress => self.public_address(reach),
            Way::Tailscale if reach.tailscale.is_empty() => Vec::new(),
            Way::Tailscale => {
                let labels: Vec<(String, String)> = reach
                    .tailscale
                    .iter()
                    .map(|m| (m.name.clone(), reach.tailscale_label(m)))
                    .collect();
                let rows: Vec<(&str, &str, bool)> = labels
                    .iter()
                    .map(|(name, said)| (name.as_str(), said.as_str(), false))
                    .collect();
                key_values(&rows)
            }
            Way::VpnApp if reach.router_state == State::Working => {
                let subnets = reach.router_subnets.join(", ");
                key_values(&[("Home subnets", &subnets, true)])
            }
            Way::VpnApp => Vec::new(),
            Way::OwnVpn => self.own_vpn(reach),
            Way::HubWireGuard => self.hub_wireguard(reach),
            Way::Cloudflare => self.cloudflare(reach),
            Way::FrontDoor => self.front_door(reach),
        }
    }

    fn public_address(&self, reach: &Reach) -> Vec<gtk::Widget> {
        let hub = &reach.hub;
        let (Some(host_id), Some(name)) = (&hub.host_id, &hub.name) else {
            return Vec::new();
        };
        let mut facts = Vec::new();
        if let Some(address) = &hub.address {
            let checked = reach.checked();
            let headers = headers_summary(&hub.front_door).unwrap_or_else(|| "None".to_owned());
            let mut rows = vec![
                ("Address", address.as_str(), true),
                ("Check", &checked, false),
            ];
            if takes_headers(address) {
                rows.push(("Proxy headers", &headers, false));
            }
            facts.extend(key_values(&rows));
        }
        let open = design::button(&format!("Open {name}"), Kind::Secondary);
        let actions = self.actions();
        let host_id = host_id.clone();
        open.connect_clicked(move |_| (actions.open_machine)(&host_id));
        facts.push(buttons(&[open]).upcast());
        facts
    }

    fn own_vpn(&self, reach: &Reach) -> Vec<gtk::Widget> {
        let imported = reach.options.imported();
        let mut facts: Vec<gtk::Widget> = Vec::new();
        match reach.options.gateway {
            GatewayState::Through { .. } => facts.push(
                label(
                    "This computer’s herder uses these configs, for the app and for itself.",
                    &["dim-label"],
                )
                .upcast(),
            ),
            GatewayState::Down { .. } => facts.push(
                design::callout(
                    Tone::Warning,
                    "This computer’s herder isn’t answering",
                    "The app connects directly until it’s back.",
                    &[],
                )
                .upcast(),
            ),
            GatewayState::Direct => {}
        }
        for tunnel in &imported {
            facts.push(self.tunnel_row(reach, tunnel).upcast());
        }
        let import = design::button(
            if imported.is_empty() {
                "Import WireGuard config…"
            } else {
                "Import another…"
            },
            Kind::Secondary,
        );
        let page = self.clone();
        import.connect_clicked(move |button| page.import_config(button));
        facts.push(buttons(&[import]).upcast());
        facts
    }

    /// An imported config's row: its mark, name and status, Try It Now while a machine it
    /// reaches is connected over another route, and a menu that removes it.
    fn tunnel_row(&self, reach: &Reach, tunnel: &Tunnel) -> adw::ActionRow {
        let working = tunnel.up
            || reach
                .tunnel_uses
                .get(&tunnel.id)
                .is_some_and(|uses| uses.iter().any(|u| u.carried));
        let mut accessories: Vec<gtk::Widget> = Vec::new();
        if let Some(used) = reach.tryable(tunnel) {
            let trying = self.state.borrow().trying.clone();
            let button = design::button(
                if trying.as_ref() == Some(&tunnel.id) {
                    "Trying…"
                } else {
                    "Try it now"
                },
                Kind::Secondary,
            );
            button.set_sensitive(trying.is_none());
            let page = self.clone();
            let id = tunnel.id.clone();
            button.connect_clicked(move |_| page.try_now(&id, &used.host_id, &used.address));
            accessories.push(button.upcast());
        }
        let removal = DestructiveAction {
            verb: "Remove".to_owned(),
            object: "WireGuard config".to_owned(),
            identity: tunnel.name.clone(),
            detail: tunnel.endpoint.clone(),
            scope: Scope::Device,
            preposition: "from".to_owned(),
            consequences: {
                let mut lost = Vec::new();
                let carried: Vec<String> = reach
                    .tunnel_uses
                    .get(&tunnel.id)
                    .map(|uses| {
                        uses.iter()
                            .filter(|u| u.carried)
                            .map(|u| u.name.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if !carried.is_empty() {
                    lost.push(format!(
                        "{} {} over another route.",
                        joined(&carried),
                        if carried.len() == 1 {
                            "reconnects"
                        } else {
                            "reconnect"
                        }
                    ));
                }
                lost
            },
            recovery: None,
            irreversible: Some(
                "Its private key is deleted from this device. To use it again, add a new client \
                 for this device on your WireGuard server and import that config."
                    .to_owned(),
            ),
        };
        let page = self.clone();
        let id = tunnel.id.clone();
        accessories.push(
            removal_menu("Remove from this device…", &removal, move || {
                let Some(ops) = page.actions().ops else {
                    return;
                };
                let result = ops.remove_wireguard(id.clone());
                page.set_error(Way::OwnVpn.key(), result.err());
                (page.actions().changed)();
            })
            .upcast(),
        );
        design::data_row(
            &tunnel.name,
            &reach.status(tunnel),
            &mark(if working { State::Working } else { State::Idle }),
            &accessories,
            false,
        )
    }

    fn try_now(&self, id: &str, host_id: &HostId, address: &str) {
        let Some(ops) = self.actions().ops else {
            return;
        };
        self.state.borrow_mut().trying = Some(id.to_owned());
        self.redraw(false);
        let page = self.clone();
        ops.connect_through(
            host_id.clone(),
            address.to_owned(),
            Box::new(move |result| {
                page.state.borrow_mut().trying = None;
                page.set_error(Way::OwnVpn.key(), result.err());
                (page.actions().changed)();
            }),
        );
    }

    /// The form that imports a config: its name and text, from a file or pasted.
    fn import_config(&self, anchor: &gtk::Button) {
        let Some(ops) = self.actions().ops else {
            return;
        };
        let page = self.clone();
        import_wireguard(anchor, ops, move || {
            page.set_error(Way::OwnVpn.key(), None);
            (page.actions().changed)();
        });
    }

    fn hub_wireguard(&self, reach: &Reach) -> Vec<gtk::Widget> {
        let options = &reach.options;
        let (Some(hub), Some(name)) = (&options.hub, &reach.hub.name) else {
            return Vec::new();
        };
        let mut facts: Vec<gtk::Widget> = Vec::new();
        if let Some(endpoint) = &options.hub_wireguard {
            let line = adw::ActionRow::builder()
                .title(if options.enrolled {
                    "This device uses it away from home"
                } else {
                    "This device joins it on its next connection"
                })
                .subtitle(endpoint)
                .use_markup(false)
                .build();
            facts.push(line.upcast());
        }
        if options.owner && options.answered {
            let on = options.hub_wireguard.is_some();
            let change = design::button(if on { "Change…" } else { "Turn on…" }, Kind::Secondary);
            {
                let (page, hub, options) = (self.clone(), hub.clone(), options.clone());
                change.connect_clicked(move |button| page.wireguard_form(button, &hub, &options));
            }
            let mut row = vec![change];
            if on {
                let off = design::button("Turn off on hub…", Kind::Danger);
                let removal = turning_off(options, name);
                let (page, hub, settings) =
                    (self.clone(), hub.clone(), options.with_wireguard(None));
                off.connect_clicked(move |button| {
                    let (page, hub, settings) = (page.clone(), hub.clone(), settings.clone());
                    design::confirm_destructive(button, &removal, move || {
                        page.set_settings(&hub, settings.clone());
                    });
                });
                row.push(off);
            }
            facts.push(buttons(&row).upcast());
        }
        facts
    }

    /// The hub's WireGuard endpoint and port, then Turn On, or Save once on.
    fn wireguard_form(&self, anchor: &gtk::Button, hub: &HostId, options: &Options) {
        let endpoint = entry_row(
            &format!("Router’s public name and port, as home.example.net:{DEFAULT_PORT}"),
            &options.wireguard_endpoint,
        );
        let port = entry_row(
            &format!("UDP port on the hub, {DEFAULT_PORT} if empty"),
            &options
                .wireguard_port
                .map(|p| p.to_string())
                .unwrap_or_default(),
        );
        let form = form(&[fields(
            "",
            "A dynamic DNS name is fine. Forward that UDP port on your router to the hub; to \
             anyone but your paired devices it looks closed.",
            &[endpoint.upcast_ref(), port.upcast_ref()],
        )
        .upcast()]);
        let on = options.hub_wireguard.is_some();
        let save = design::button(if on { "Save" } else { "Turn on" }, Kind::Primary);
        save.set_sensitive(options.wireguard_endpoint.contains(':'));
        {
            let save = save.clone();
            endpoint.connect_changed(move |entry| save.set_sensitive(entry.text().contains(':')));
        }
        let dialog = sheet("herder’s VPN", None, &form, &save);
        let (page, hub, options, closing) =
            (self.clone(), hub.clone(), options.clone(), dialog.clone());
        save.connect_clicked(move |_| {
            let settings = WireGuardSettings {
                port: port.text().trim().parse().unwrap_or(DEFAULT_PORT),
                endpoint: endpoint.text().trim().to_owned(),
            };
            page.set_settings(&hub, options.with_wireguard(Some(settings)));
            closing.close();
        });
        dialog.present(Some(anchor));
    }

    fn set_settings(&self, hub: &HostId, settings: herder_protocol::RemoteAccessSettings) {
        (self.actions().ask)(
            hub,
            CommandBody::SetRemoteAccess {
                settings: Box::new(settings),
            },
        );
    }

    fn cloudflare(&self, reach: &Reach) -> Vec<gtk::Widget> {
        let options = &reach.options;
        let (Some(hub), Some(name)) = (&options.hub, &reach.hub.name) else {
            return Vec::new();
        };
        let mut facts: Vec<gtk::Widget> = Vec::new();
        let said: Vec<(&str, String)> = [("Tunnel", &options.tunnel), ("Relay", &options.relay)]
            .into_iter()
            .filter_map(|(key, status)| status.as_ref().map(|status| (key, status.said())))
            .collect();
        if !said.is_empty() {
            let rows: Vec<(&str, &str, bool)> = said
                .iter()
                .map(|(key, value)| (*key, value.as_str(), false))
                .collect();
            facts.extend(key_values(&rows));
        }
        if options.owner && options.answered {
            let set_up = options.cloudflare();
            let change = design::button(
                if set_up.is_some() {
                    "Change…"
                } else {
                    "Set up…"
                },
                Kind::Secondary,
            );
            {
                let (page, hub, options) = (self.clone(), hub.clone(), options.clone());
                change.connect_clicked(move |button| page.cloudflare_form(button, &hub, &options));
            }
            let mut row = vec![change];
            if let Some(settings) = set_up {
                let remove = design::button("Remove from hub…", Kind::Danger);
                let removal = DestructiveAction {
                    verb: "Remove".to_owned(),
                    object: "Cloudflare".to_owned(),
                    identity: settings
                        .tunnel_hostname
                        .clone()
                        .unwrap_or_else(|| "relay".to_owned()),
                    detail: String::new(),
                    scope: Scope::Hub(name.clone()),
                    preposition: "from".to_owned(),
                    consequences: vec![
                        "The hub deletes the tunnel and the relay it made in your Cloudflare \
                         account, and their addresses stop answering."
                            .to_owned(),
                        "Every device and machine that uses them reconnects another way."
                            .to_owned(),
                    ],
                    recovery: Some(
                        "Set it up again; the API token stays in the hub’s secrets.".to_owned(),
                    ),
                    irreversible: None,
                };
                let (page, hub, settings) =
                    (self.clone(), hub.clone(), options.with_cloudflare(None));
                remove.connect_clicked(move |button| {
                    let (page, hub, settings) = (page.clone(), hub.clone(), settings.clone());
                    design::confirm_destructive(button, &removal, move || {
                        page.set_settings(&hub, settings.clone());
                    });
                });
                row.push(remove);
            }
            facts.push(buttons(&row).upcast());
        }
        facts
    }

    /// The Cloudflare account and API token, then the tunnel's hostname and the relay.
    fn cloudflare_form(&self, anchor: &gtk::Button, hub: &HostId, options: &Options) {
        let account = entry_row("Account ID", &options.cloudflare_account);
        let kept = options.cloudflare_token.is_some();
        let token = adw::PasswordEntryRow::builder()
            .title(if kept {
                "API token, kept; type to replace"
            } else {
                "API token"
            })
            .build();
        let hostname = entry_row(
            "Tunnel hostname on your zone, as hub.example.com",
            &options.tunnel_hostname,
        );
        let relay = adw::SwitchRow::builder()
            .title("Relay")
            .subtitle("For no public IP and no domain: on workers.dev.")
            .active(options.relay_on)
            .build();
        let form = form(&[
            fields(
                "",
                "The token stays on the hub, as a secret no device or machine reads back. It \
                 needs Workers Scripts, Cloudflare Tunnel and DNS edit.",
                &[account.upcast_ref(), token.upcast_ref()],
            )
            .upcast(),
            fields(
                "",
                "A tunnel hostname, the relay, or both.",
                &[hostname.upcast_ref(), relay.upcast_ref()],
            )
            .upcast(),
        ]);
        let save = design::button("Set up", Kind::Primary);
        let complete: Rc<dyn Fn()> = {
            let (account, token, hostname, relay, save) = (
                account.clone(),
                token.clone(),
                hostname.clone(),
                relay.clone(),
                save.clone(),
            );
            Rc::new(move || {
                save.set_sensitive(
                    !account.text().trim().is_empty()
                        && (!token.text().is_empty() || kept)
                        && (relay.is_active() || !hostname.text().trim().is_empty()),
                );
            })
        };
        complete();
        for entry in [&account, token.upcast_ref(), &hostname] {
            let complete = Rc::clone(&complete);
            entry.connect_changed(move |_| complete());
        }
        relay.connect_active_notify(move |_| complete());
        let dialog = sheet("Cloudflare", None, &form, &save);
        let (page, hub, options, closing) =
            (self.clone(), hub.clone(), options.clone(), dialog.clone());
        save.connect_clicked(move |_| {
            let host = hostname.text().trim().to_owned();
            let settings = CloudflareSettings {
                account_id: account.text().trim().to_owned(),
                api_token: options.cloudflare_token.clone().unwrap_or(SecretRef {
                    set: Some(TOKEN_SET.to_owned()),
                    name: TOKEN_NAME.to_owned(),
                }),
                relay: relay.is_active(),
                tunnel_hostname: (!host.is_empty()).then_some(host),
            };
            let typed = token.text().trim().to_owned();
            page.put_then_set(&hub, typed, options.with_cloudflare(Some(settings)));
            closing.close();
        });
        dialog.present(Some(anchor));
    }

    /// Keeps `token` as the hub's Cloudflare API token, in its own set (created when the hub
    /// lacks it), then sets `settings`. The token is never read back.
    fn put_then_set(
        &self,
        hub: &HostId,
        token: String,
        settings: herder_protocol::RemoteAccessSettings,
    ) {
        let Some(sender) = self.actions().sender else {
            return;
        };
        let page = self.clone();
        let hub = hub.clone();
        glib::spawn_future_local(async move {
            if !token.is_empty() {
                let put = async {
                    let Ok(CommandResult::Secrets { sets, .. }) =
                        sender(hub.clone(), CommandBody::ListSecrets).await
                    else {
                        return Err("the hub did not list its secrets".to_owned());
                    };
                    if !sets.iter().any(|set| set.name == TOKEN_SET) {
                        sender(
                            hub.clone(),
                            CommandBody::CreateSecretSet {
                                set: TOKEN_SET.to_owned(),
                                assertion: None,
                            },
                        )
                        .await?;
                    }
                    let value = SecretValue::new(token)
                        .ok_or_else(|| "That token is too long.".to_owned())?;
                    sender(
                        hub.clone(),
                        CommandBody::PutSecret {
                            set: TOKEN_SET.to_owned(),
                            name: TOKEN_NAME.to_owned(),
                            description: "Cloudflare API token the hub sets up its relay and \
                                          tunnel with"
                                .to_owned(),
                            value,
                            assertion: None,
                        },
                    )
                    .await
                    .map(|_| ())
                };
                if let Err(err) = put.await {
                    page.set_error(Way::Cloudflare.key(), Some(err));
                    return;
                }
            }
            page.set_error(Way::Cloudflare.key(), None);
            page.set_settings(&hub, settings);
        });
    }

    /// The browser sign-in: Sign in… while the login in front of the hub's tunnel asks for
    /// one, opening it in the browser.
    fn front_door(&self, reach: &Reach) -> Vec<gtk::Widget> {
        let (Some(title), Some(address), Some(hub)) =
            (&reach.hub.sign_in, &reach.hub.address, &reach.hub.host_id)
        else {
            return Vec::new();
        };
        let signing_in = self.state.borrow().signing_in;
        let button = design::button(title, Kind::Primary);
        button.set_sensitive(!signing_in);
        let (page, hub, address) = (self.clone(), hub.clone(), address.clone());
        button.connect_clicked(move |button| page.sign_in(button, &hub, &address));
        let line = buttons(&[button]);
        if signing_in {
            line.append(&label(
                "Waiting for you to sign in in the browser…",
                &["dim-label", "caption"],
            ));
        }
        vec![line.upcast()]
    }

    fn sign_in(&self, anchor: &gtk::Button, hub: &HostId, address: &str) {
        let Some(ops) = self.actions().ops else {
            return;
        };
        self.state.borrow_mut().signing_in = true;
        self.set_error(Way::FrontDoor.key(), None);
        let window = anchor.root().and_downcast::<gtk::Window>();
        let page = self.clone();
        ops.front_door_sign_in(
            hub.clone(),
            address.to_owned(),
            Box::new(move |url| {
                gtk::UriLauncher::new(&url).launch(window.as_ref(), gio::Cancellable::NONE, |_| {});
            }),
            Box::new(move |result| {
                page.state.borrow_mut().signing_in = false;
                page.set_error(Way::FrontDoor.key(), result.err());
            }),
        );
    }
}

/// Turns herder's VPN on at the hub with these settings, then uses it on this device, and
/// says how that went.
pub type TurnOn = Rc<dyn Fn(WireGuardSettings, Box<dyn FnOnce(Result<(), String>)>)>;

/// Hub › Needs you's Set up… for an owner whose machines work only at home: herder's VPN on
/// the hub in three plain steps, as the Mac app's `RemoteAccessSetupSheet`. The home's public
/// address, the router's port forward with the hub's own values (`lan` its home address), then
/// Turn on.
// screen: remote-access-setup
pub fn setup(
    anchor: &impl IsA<gtk::Widget>,
    reach: &Reach,
    lan: Option<&str>,
    turn_on: TurnOn,
) -> adw::Dialog {
    let options = &reach.options;
    let hub_name = reach
        .hub
        .name
        .clone()
        .unwrap_or_else(|| "the hub".to_owned());
    let port = options.wireguard_port.unwrap_or(DEFAULT_PORT);
    let address = entry_row(
        "Public IP or name, as 203.0.113.7 or home.example.net",
        &remote::host_of(&options.wireguard_endpoint),
    );
    let first = fields(
        "1 · Your home’s public address",
        "Your router’s status page shows it. A dynamic DNS name is fine.",
        &[address.upcast_ref()],
    );
    let problem = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let second = adw::PreferencesGroup::builder()
        .title("2 · Forward one port on your router")
        .description(remote::forward(port, lan, &hub_name))
        .build();
    let third = adw::PreferencesGroup::builder()
        .title("3 · Turn it on")
        .description(
            "Only your paired devices get an answer; to anyone else the port looks closed.",
        )
        .build();
    let said = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let steps = gtk::Box::new(gtk::Orientation::Vertical, 16);
    for part in [
        first.upcast_ref::<gtk::Widget>(),
        problem.upcast_ref(),
        second.upcast_ref(),
        third.upcast_ref(),
    ] {
        steps.append(part);
    }
    let content = form(&[steps.clone().upcast(), said.clone().upcast()]);
    let turn = design::button("Turn on", Kind::Primary);
    let answered = options.answered;
    let check = {
        let (turn, problem) = (turn.clone(), problem.clone());
        move |typed: &str| {
            let home = remote::HomeAddress::new(typed, port);
            while let Some(child) = problem.first_child() {
                problem.remove(&child);
            }
            if let Some((title, message)) = home.problem() {
                problem.append(&design::callout(Tone::Warning, title, message, &[]));
            }
            turn.set_sensitive(answered && matches!(home, remote::HomeAddress::Reachable(_)));
        }
    };
    check(&address.text());
    address.connect_changed(move |entry| check(&entry.text()));
    let dialog = sheet(
        "Reach your machines from anywhere",
        Some(&format!("herder’s VPN, on {hub_name}")),
        &content,
        &turn,
    );
    let done = Rc::new(std::cell::Cell::new(false));
    let closing = dialog.clone();
    turn.connect_clicked(move |turn| {
        if done.get() {
            closing.close();
            return;
        }
        let remote::HomeAddress::Reachable(endpoint) =
            remote::HomeAddress::new(&address.text(), port)
        else {
            return;
        };
        turn.set_sensitive(false);
        let (turn, steps, said, done) = (turn.clone(), steps.clone(), said.clone(), done.clone());
        turn_on(
            WireGuardSettings { port, endpoint },
            Box::new(move |result| {
                while let Some(child) = said.first_child() {
                    said.remove(&child);
                }
                match result {
                    Ok(()) => {
                        steps.set_visible(false);
                        said.append(&design::callout(
                            Tone::Success,
                            "herder’s VPN is on",
                            "It shows as working once a device uses it away from home. Your \
                             devices join it on their own, each on its next connection.",
                            &[],
                        ));
                        turn.set_label("Done");
                        done.set(true);
                    }
                    Err(err) => {
                        said.append(&design::callout(
                            Tone::Danger,
                            "Couldn’t turn it on",
                            &err,
                            &[],
                        ));
                    }
                }
                turn.set_sensitive(true);
            }),
        );
    });
    dialog.present(Some(anchor));
    dialog
}

/// Turning the hub's WireGuard off, stated in full: every machine on the hub loses it.
pub fn turning_off(options: &Options, hub: &str) -> DestructiveAction {
    DestructiveAction {
        verb: "Turn off".to_owned(),
        object: "Hub WireGuard".to_owned(),
        identity: options.hub_wireguard.clone().unwrap_or_default(),
        detail: String::new(),
        scope: Scope::Hub(hub.to_owned()),
        preposition: "on".to_owned(),
        consequences: vec![
            "Every device and machine that uses it loses this route and reconnects another way."
                .to_owned(),
        ],
        recovery: None,
        irreversible: Some(
            "The hub’s WireGuard keys and every device’s pairing are deleted. Turned on again, it \
             has new keys, and each device joins it again on its next connection."
                .to_owned(),
        ),
    }
}

/// An option's name and its numbered steps, commands in monospace.
fn steps_of(option: &SetupOption) -> gtk::Box {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.append(&label(option.title, &["heading"]));
    for (index, step) in option.steps.iter().enumerate() {
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let number = unwrapped(
            &format!("{}.", index + 1),
            &["dim-label", "caption", "numeric"],
        );
        number.set_valign(gtk::Align::Start);
        line.append(&number);
        let text = label("", &["dim-label"]);
        text.set_markup(&markup(step));
        text.set_selectable(true);
        text.set_hexpand(true);
        line.append(&text);
        content.append(&line);
    }
    content
}

/// A menu behind a "…" button holding one removal, which asks through `action`'s
/// confirmation before `perform` runs.
pub fn removal_menu(
    title: &str,
    action: &DestructiveAction,
    perform: impl Fn() + 'static,
) -> gtk::MenuButton {
    let remove = design::button(title, Kind::Danger);
    remove.add_css_class("flat");
    let popover = gtk::Popover::builder().child(&remove).build();
    let menu = gtk::MenuButton::builder()
        .icon_name("view-more-symbolic")
        .popover(&popover)
        .tooltip_text("More")
        .valign(gtk::Align::Center)
        .build();
    menu.add_css_class("flat");
    let (action, perform, anchor) = (action.clone(), Rc::new(perform), menu.clone());
    remove.connect_clicked(move |_| {
        popover.popdown();
        let perform = Rc::clone(&perform);
        design::confirm_destructive(&anchor, &action, move || perform());
    });
    menu
}

/// A multi-line text input in the inputs' style.
fn text_area(placeholder: &str, height: i32) -> gtk::TextView {
    let text = gtk::TextView::builder()
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(8)
        .bottom_margin(8)
        .left_margin(8)
        .right_margin(8)
        .build();
    text.add_css_class("ds-text-area");
    text.set_size_request(-1, height);
    text.update_property(&[gtk::accessible::Property::Placeholder(placeholder)]);
    text
}

/// A form's text area under its title and help, as a group's content.
fn field(title: &str, help: &str, area: &gtk::TextView) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(title)
        .description(help)
        .build();
    group.add(area);
    group
}

/// A dialog's form: its fields one under another.
fn form(fields: &[gtk::Widget]) -> gtk::Box {
    let form = gtk::Box::new(gtk::Orientation::Vertical, 16);
    form.set_margin_top(16);
    form.set_margin_bottom(24);
    form.set_margin_start(24);
    form.set_margin_end(24);
    for field in fields {
        form.append(field);
    }
    form
}

/// The form that imports a WireGuard config, its name and text, from a file or pasted,
/// presented over `anchor`; `imported` runs once it is.
pub fn import_wireguard(
    anchor: &impl IsA<gtk::Widget>,
    ops: Rc<dyn MachineOps>,
    imported: impl Fn() + 'static,
) {
    let name = entry_row("Name", "");
    let text = text_area("[Interface]\nPrivateKey = …\n\n[Peer]\nEndpoint = …", 160);
    let choose = design::button("Choose file…", Kind::Secondary);
    let message = label("", &["error", "caption"]);
    message.set_visible(false);
    let form = form(&[
        fields(
            "",
            "Optional; it names the config in this list.",
            &[name.upcast_ref()],
        )
        .upcast(),
        field(
            "Config",
            "Its private key stays on this device. herder carries only its own connections \
             through it, so another VPN here stays on.",
            &text,
        )
        .upcast(),
        buttons(std::slice::from_ref(&choose)).upcast(),
        message.clone().upcast(),
    ]);
    let import = design::button("Import", Kind::Primary);
    import.set_sensitive(false);
    {
        let import = import.clone();
        text.buffer().connect_changed(move |buffer| {
            let typed = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            import.set_sensitive(!typed.trim().is_empty());
        });
    }
    {
        let (buffer, name) = (text.buffer(), name.clone());
        choose.connect_clicked(move |choose| {
            let dialog = gtk::FileDialog::builder()
                .title("Choose a WireGuard Config")
                .build();
            let (buffer, name) = (buffer.clone(), name.clone());
            let window = choose.root().and_downcast::<gtk::Window>();
            dialog.open(window.as_ref(), gio::Cancellable::NONE, move |picked| {
                let Ok(file) = picked else {
                    return;
                };
                if let Ok((bytes, _)) = file.load_contents(gio::Cancellable::NONE) {
                    buffer.set_text(&String::from_utf8_lossy(&bytes));
                }
                if name.text().is_empty()
                    && let Some(stem) = file
                        .path()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
                {
                    name.set_text(&stem);
                }
            });
        });
    }
    let dialog = sheet("Import WireGuard Config", None, &form, &import);
    let closing = dialog.clone();
    import.connect_clicked(move |_| {
        let buffer = text.buffer();
        let typed = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        let named = name.text().trim().to_owned();
        let named = if named.is_empty() {
            "WireGuard".to_owned()
        } else {
            named
        };
        match ops.import_wireguard(named, typed.to_string()) {
            Ok(()) => {
                closing.close();
                imported();
            }
            Err(err) => crate::mcp::show(&message, &err, true),
        }
    });
    dialog.present(Some(anchor));
}

/// A dialog with a header bar holding `title`, an optional subtitle, and `action` at its end.
fn sheet(
    title: &str,
    subtitle: Option<&str>,
    content: &impl IsA<gtk::Widget>,
    action: &gtk::Button,
) -> adw::Dialog {
    let header = adw::HeaderBar::builder()
        .title_widget(
            &adw::WindowTitle::builder()
                .title(title)
                .subtitle(subtitle.unwrap_or_default())
                .build(),
        )
        .build();
    header.pack_end(action);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(content));
    adw::Dialog::builder()
        .child(&view)
        .content_width(480)
        .build()
}

/// Sets the headers one of a machine's tunnel addresses sends on its upgrade, presented over
/// `anchor`. The values set are not shown: typing replaces them all, and Remove drops them.
// screen: address-headers
pub fn address_headers(
    anchor: &impl IsA<gtk::Widget>,
    ops: Rc<dyn MachineOps>,
    host_id: &HostId,
    address: &str,
    names: &[String],
) -> adw::Dialog {
    let dialog = address_headers_dialog(ops, host_id, address, names);
    dialog.present(Some(anchor));
    dialog
}

/// The proxy headers dialog, not yet presented.
pub fn address_headers_dialog(
    ops: Rc<dyn MachineOps>,
    host_id: &HostId,
    address: &str,
    names: &[String],
) -> adw::Dialog {
    let text = text_area("CF-Access-Client-Id: …", 96);
    let help = match headers_summary(names) {
        Some(sent) => format!(
            "One per line, as Name: value. {sent} now; saving replaces them. Kept on this \
             device only, never sent to the machine."
        ),
        None => "One per line, as Name: value; for Cloudflare Access, the service token’s \
                 CF-Access-Client-Id and CF-Access-Client-Secret. Kept on this device only, \
                 never sent to the machine."
            .to_owned(),
    };
    let message = label("", &["error", "caption"]);
    message.set_visible(false);
    let remove = design::button("Remove headers…", Kind::Danger);
    let mut fields: Vec<gtk::Widget> = vec![
        field("Headers", &help, &text).upcast(),
        message.clone().upcast(),
    ];
    if !names.is_empty() {
        fields.push(buttons(std::slice::from_ref(&remove)).upcast());
    }
    let content = form(&fields);
    let save = design::button("Save", Kind::Primary);
    let dialog = sheet("Proxy headers", Some(address), &content, &save);
    let save_with: Rc<dyn Fn(HashMap<String, String>)> = {
        let (ops, host_id, address, message, dialog) = (
            ops,
            host_id.clone(),
            address.to_owned(),
            message.clone(),
            dialog.clone(),
        );
        Rc::new(move |headers| {
            match ops.set_address_headers(host_id.clone(), address.clone(), headers) {
                Ok(()) => {
                    dialog.close();
                }
                Err(err) => crate::mcp::show(&message, &err, true),
            }
        })
    };
    {
        let removal = DestructiveAction {
            verb: "Remove".to_owned(),
            object: "proxy headers".to_owned(),
            identity: names.join(", "),
            detail: address.to_owned(),
            scope: Scope::Device,
            preposition: "on".to_owned(),
            consequences: vec![
                "The login in front of this address stops letting this device through until \
                 it signs in another way."
                    .to_owned(),
            ],
            recovery: Some("Paste the service token’s headers again.".to_owned()),
            irreversible: None,
        };
        let save_with = Rc::clone(&save_with);
        remove.connect_clicked(move |button| {
            let save_with = Rc::clone(&save_with);
            design::confirm_destructive(button, &removal, move || save_with(HashMap::new()));
        });
    }
    save.connect_clicked(move |_| {
        let buffer = text.buffer();
        let typed = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        match remote::parse_headers(&typed) {
            Ok(headers) => save_with(headers),
            Err(err) => crate::mcp::show(&message, &err, true),
        }
    });
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_read_as_markup() {
        assert_eq!(
            markup("Run `a <b>` then **Set Up…** & go"),
            "Run <tt>a &lt;b&gt;</tt> then <b>Set Up…</b> &amp; go"
        );
        // Stars inside code stay.
        assert_eq!(markup("`**x**`"), "<tt>**x**</tt>");
    }

    /// The steps name the import button as it reads above them.
    #[test]
    fn the_import_step_names_the_button_shown() {
        let reach = |tunnels| {
            Reach::new(
                &[],
                None,
                &std::collections::HashMap::new(),
                &[],
                &Sightings::default(),
                Options {
                    tunnels,
                    ..Options::default()
                },
                "2026-12-01T12:00:00Z".parse().expect("a time"),
            )
        };
        let import = |reach: &Reach| own_vpn_steps(reach)[0].steps[1].clone();
        assert!(import(&reach(Vec::new())).starts_with("Click **Import WireGuard config…**"));
        let tunnel = Tunnel {
            id: "home".to_owned(),
            name: "Home router".to_owned(),
            endpoint: "home.example.net:51821".to_owned(),
            allowed_ips: vec!["192.168.1.0/24".to_owned()],
            up: false,
            hub: None,
        };
        assert!(import(&reach(vec![tunnel])).starts_with("Click **Import another…**"));
    }
}
