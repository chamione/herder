//! Integrations, for the owners of a machine, as the Mac app's: one row each for Slack,
//! Telegram, web artifacts, Scheduled jobs, Basecamp, Jira and the personal agent, whatever
//! number of bots and hubs they have, then the rest of the catalog, coming soon
//! (docs/integrations.md). Slack's and Telegram's rows open their bots, each opening its page;
//! web artifacts' opens each owned hub's settings (`web_artifacts`); Scheduled jobs' opens each
//! hub's (`jobs`); Basecamp's and Jira's open each hub's (`trackers`); the personal agent's
//! opens it on the hub the person's agent lives on (`personal_agent`).
//! The logos are the Mac app's files, under their licences
//! (`apple/HerderKit/Sources/HerderKit/Resources/IntegrationLogos/NOTICE.md`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    Bot, BotDefaults, BotId, BotKind, BotState, BotStatus, BotUser, CommandBody, CommandResult,
    HostId, PermissionMode, PersonalAgent, Provider, Role, ScheduledJobs, SecretRef, SecretValue,
    Tracker, TrackerIntegration, WebArtifacts,
};

use crate::design::Tone;
use crate::hub::is_hub;
use crate::session_view::Sender;
use crate::trackers::HubTracker;

/// An integration of the catalog.
pub struct Integration {
    pub name: &'static str,
    /// Its logo, by its file among the Mac app's.
    pub logo: &'static str,
    /// The bot it installs as; `None` for one that is coming soon, which has no action.
    pub installs: Option<BotKind>,
}

pub const CATALOG: &[Integration] = &[
    Integration {
        name: "Slack",
        logo: "slack",
        installs: Some(BotKind::Slack),
    },
    Integration {
        name: "Telegram",
        logo: "telegram",
        installs: Some(BotKind::Telegram),
    },
    Integration {
        name: "GitHub",
        logo: "github",
        installs: None,
    },
    Integration {
        name: "Linear",
        logo: "linear",
        installs: None,
    },
    Integration {
        name: "Sentry",
        logo: "sentry",
        installs: None,
    },
    Integration {
        name: "Discord",
        logo: "discord",
        installs: None,
    },
    Integration {
        name: "Playwright",
        logo: "playwright",
        installs: None,
    },
    Integration {
        name: "Figma",
        logo: "figma",
        installs: None,
    },
    Integration {
        name: "Postgres",
        logo: "postgresql",
        installs: None,
    },
    Integration {
        name: "PagerDuty",
        logo: "pagerduty",
        installs: None,
    },
];

macro_rules! logos {
    ($($name:literal),*) => {
        &[$(($name, include_bytes!(concat!(
            "../../apple/HerderKit/Sources/HerderKit/Resources/IntegrationLogos/", $name, ".svg"
        )))),*]
    };
}

/// The logos' SVG files, the Mac app's.
const LOGOS: &[(&str, &[u8])] = logos!(
    "basecamp",
    "slack",
    "telegram",
    "github",
    "linear",
    "jira",
    "sentry",
    "discord",
    "playwright",
    "figma",
    "postgresql",
    "pagerduty"
);

/// The logo of the integration a bot of `kind` belongs to.
fn kind_logo(kind: BotKind) -> Option<&'static str> {
    CATALOG
        .iter()
        .find(|integration| integration.installs == Some(kind))
        .map(|integration| integration.logo)
}

/// An integration's tile: its logo in white on its brand's colour (`logo-<name>` in
/// style.css); a neutral symbol for a chat with no logo.
pub fn logo(name: Option<&str>, size: i32) -> gtk::Widget {
    tile(name, "chat-bubbles-symbolic", size)
}

/// An integration's tile, with `icon` on the neutral tile when it has no logo.
fn tile(name: Option<&str>, icon: &str, size: i32) -> gtk::Widget {
    let tile = gtk::Box::builder()
        .width_request(size)
        .height_request(size)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .build();
    tile.add_css_class("logo-tile");
    let mark = name
        .and_then(|name| LOGOS.iter().find(|(logo, _)| *logo == name))
        .and_then(|(name, svg)| {
            tile.add_css_class(&format!("logo-{name}"));
            white(svg, size * 3 / 5)
        });
    let image = match mark {
        Some(texture) => gtk::Image::from_paintable(Some(&texture)),
        None => {
            // No brand colour under it: the glyph takes the text's, to read in light mode too.
            tile.add_css_class("logo-neutral");
            gtk::Image::from_icon_name(icon)
        }
    };
    image.set_pixel_size(size * 3 / 5);
    image.set_halign(gtk::Align::Center);
    image.set_valign(gtk::Align::Center);
    image.set_hexpand(true);
    tile.append(&image);
    // The image fills the tile, which keeps to its size in the row.
    tile.set_hexpand(false);
    tile.upcast()
}

/// `svg` drawn in white at `size` pixels, twice over for a sharp tile on a HiDPI screen.
fn white(svg: &[u8], size: i32) -> Option<gdk::Texture> {
    let svg = String::from_utf8_lossy(svg).replacen("<svg ", "<svg fill=\"#ffffff\" ", 1);
    let loader = gtk::gdk_pixbuf::PixbufLoader::with_type("svg").ok()?;
    loader.set_size(size * 2, size * 2);
    loader.write(svg.as_bytes()).ok()?;
    loader.close().ok()?;
    loader
        .pixbuf()
        .map(|pixbuf| gdk::Texture::for_pixbuf(&pixbuf))
}

/// A chat's name.
pub fn kind_label(kind: BotKind) -> &'static str {
    match kind {
        BotKind::Slack => "Slack",
        BotKind::Telegram => "Telegram",
        BotKind::Unknown => "Chat",
    }
}

/// A bot's connection, in a word or two.
pub fn state_label(state: BotState) -> &'static str {
    match state {
        BotState::Connecting => "Connecting",
        BotState::Connected => "Connected",
        BotState::WaitingForHub => "Waiting for the hub",
        BotState::TokenRejected => "Token rejected",
        BotState::Unsupported => "Not supported here",
        BotState::Unknown => "Unknown",
    }
}

/// What to do about a bot's connection, in a few words, when anything; [`state_fix`] says why.
fn state_action(state: BotState) -> Option<&'static str> {
    match state {
        BotState::WaitingForHub => Some("Check the hub"),
        BotState::TokenRejected => Some("Add the bot again with new tokens"),
        BotState::Unsupported => Some("Update herder on this machine"),
        BotState::Connecting | BotState::Connected | BotState::Unknown => None,
    }
}

/// What to do about a bot's connection, when anything.
fn state_fix(state: BotState) -> Option<&'static str> {
    match state {
        BotState::WaitingForHub => Some(
            "The machine cannot read the bot’s tokens from its hub. It retries; check the hub \
             is up and its set is granted to the machine.",
        ),
        BotState::TokenRejected => {
            Some("The chat refused the bot’s tokens. Add the bot again with new ones.")
        }
        BotState::Unsupported => Some("This machine’s herder cannot run bots of this kind yet."),
        BotState::Connecting | BotState::Connected | BotState::Unknown => None,
    }
}

/// The machines whose bots this device lists: connected daemons it owns, not hubs.
pub fn bot_machines(machines: &[Machine]) -> Vec<&Machine> {
    machines
        .iter()
        .filter(|m| {
            m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected && !is_hub(m)
        })
        .collect()
}

/// Whether this device owns a machine, the only ones who see Integrations: installing one
/// keeps its tokens on a machine.
pub fn shows_integrations(machines: &[Machine]) -> bool {
    machines.iter().any(|m| m.role == Some(Role::Owner))
}

/// A machine's bots, as it last listed them.
#[derive(Clone, Debug, Default, PartialEq)]
struct MachineBots {
    /// `None` while asking.
    bots: Option<Result<Vec<Bot>, String>>,
    statuses: HashMap<BotId, BotStatus>,
    /// The hub the machine is linked to, whose people's messages its bots send to their
    /// personal agents; `None` when it is linked to none, or has not said.
    hub: Option<herder_protocol::LinkedHub>,
}

impl MachineBots {
    fn list(&self) -> &[Bot] {
        match &self.bots {
            Some(Ok(bots)) => bots,
            _ => &[],
        }
    }
}

/// A bot as an installed integration: one this device manages opens as its page; one it
/// can't says why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledBot {
    pub host_id: HostId,
    pub bot_id: BotId,
    pub kind: BotKind,
    pub name: String,
    pub machine: String,
    pub state: Option<BotState>,
    pub people: Option<usize>,
    pub reason: Option<String>,
}

impl InstalledBot {
    /// "studio · 2 people", or why this device can't manage it. Its kind's page lists it, so
    /// the kind goes unsaid.
    pub fn detail(&self) -> String {
        if let Some(reason) = &self.reason {
            return reason.clone();
        }
        let mut parts = vec![self.machine.clone()];
        if let Some(people) = self.people {
            parts.push(people_count(people));
        }
        parts.join(" · ")
    }
}

fn people_count(people: usize) -> String {
    if people == 1 {
        "1 person".to_owned()
    } else {
        format!("{people} people")
    }
}

/// The bots of the machines this device lists bots of, by name; then each bot the sessions
/// name as theirs that this device can't manage, with why: its machine is offline, owned by
/// someone else or reached only through a hub, or no longer has it.
fn installed(machines: &[Machine], bots: &HashMap<HostId, MachineBots>) -> Vec<InstalledBot> {
    let mut managed: Vec<InstalledBot> = bot_machines(machines)
        .into_iter()
        .flat_map(|machine| {
            let list = bots.get(&machine.host_id).cloned().unwrap_or_default();
            list.list()
                .iter()
                .map(|bot| InstalledBot {
                    host_id: machine.host_id.clone(),
                    bot_id: bot.bot_id.clone(),
                    kind: bot.kind,
                    name: bot.name.clone(),
                    machine: machine.name.clone(),
                    state: list.statuses.get(&bot.bot_id).map(|status| status.state),
                    people: Some(bot.allow.len()),
                    reason: None,
                })
                .collect::<Vec<_>>()
        })
        .collect();
    managed.sort_by(|a, b| (&a.name, &a.machine).cmp(&(&b.name, &b.machine)));
    // The bots the sessions came from, each once, by its host.
    let mut seen: Vec<(HostId, BotId, BotKind)> = Vec::new();
    for machine in machines {
        for head in &machine.sessions {
            if let Some(origin) = &head.origin {
                let host = head.host_id.clone().unwrap_or(machine.host_id.clone());
                if !seen
                    .iter()
                    .any(|(h, b, _)| h == &host && b == &origin.bot_id)
                {
                    seen.push((host, origin.bot_id.clone(), origin.kind));
                }
            }
        }
    }
    seen.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    let unmanaged = seen.into_iter().filter_map(|(host_id, bot_id, kind)| {
        let paired = machines.iter().find(|m| m.host_id == host_id && !is_hub(m));
        let name = paired.map(|m| m.name.clone()).unwrap_or_else(|| {
            machines
                .iter()
                .flat_map(|m| &m.hosts)
                .find(|h| h.host_id == host_id)
                .map_or_else(|| host_id.to_string(), |h| h.host_name.clone())
        });
        let reason = match paired {
            Some(m) if m.connection != ConnectionState::Connected => format!("{name} is offline."),
            Some(m) if m.role != Some(Role::Owner) => {
                format!("Only {name}’s owners manage its bots.")
            }
            Some(_) => match bots.get(&host_id).and_then(|b| b.bots.as_ref()) {
                Some(Ok(list)) if !list.iter().any(|b| b.bot_id == bot_id) => {
                    format!("{name} no longer has this bot.")
                }
                _ => return None,
            },
            None => format!(
                "This device reaches {name} only through a hub; add {name} to manage its bots."
            ),
        };
        Some(InstalledBot {
            name: bots
                .get(&host_id)
                .and_then(|b| b.list().iter().find(|b| b.bot_id == bot_id))
                .map_or_else(|| bot_id.to_string(), |b| b.name.clone()),
            host_id,
            bot_id,
            kind,
            machine: name,
            state: None,
            people: None,
            reason: Some(reason),
        })
    });
    managed.extend(unmanaged);
    managed
}

/// What an Integrations row says of every instance of its integration, in one line, and
/// whether there is none yet: then the row offers Set up rather than opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub text: String,
    /// The tone of the dot before the text; `None` for none.
    pub tone: Option<Tone>,
    pub set_up: bool,
}

impl Summary {
    fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            tone: None,
            set_up: false,
        }
    }

    fn toned(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone: Some(tone),
            set_up: false,
        }
    }

    fn not_set_up() -> Self {
        Self {
            set_up: true,
            ..Self::plain("Not set up")
        }
    }

    /// Slack's or Telegram's, from the fleet's `bots` of every kind: "Not set up",
    /// "1 workspace · Connected", "2 bots · 1 needs attention". Empty while machines are still
    /// asked and none is known yet; `failed` when a machine could not list its bots.
    pub fn bots(bots: &[InstalledBot], kind: BotKind, asking: bool, failed: bool) -> Self {
        let listed: Vec<&InstalledBot> = bots.iter().filter(|bot| bot.kind == kind).collect();
        if listed.is_empty() {
            return if asking {
                Self::plain("")
            } else if failed {
                Self::toned("Couldn’t list the bots", Tone::Warning)
            } else {
                Self::not_set_up()
            };
        }
        let noun = if kind == BotKind::Slack {
            "workspace"
        } else {
            "bot"
        };
        let count = match listed.len() {
            1 => format!("1 {noun}"),
            n => format!("{n} {noun}s"),
        };
        let attention = listed
            .iter()
            .filter(|bot| bot.state.and_then(state_action).is_some())
            .count();
        if attention > 0 {
            let verb = if attention == 1 { "needs" } else { "need" };
            return Self::toned(
                format!("{count} · {attention} {verb} attention"),
                Tone::Warning,
            );
        }
        let states: Vec<BotState> = listed.iter().filter_map(|bot| bot.state).collect();
        match states.first() {
            Some(&state) if states.len() == listed.len() && states.iter().all(|s| *s == state) => {
                Self::toned(
                    format!("{count} · {}", state_label(state)),
                    state_tone(state),
                )
            }
            _ => Self::plain(&count),
        }
    }

    /// Web artifacts', from how each owned hub's stand: "On · herder.example.com",
    /// "On for 2 hubs", "Not set up", "Can’t reach", or "Needs a hub" with none.
    pub fn web(hubs: &[HubWeb]) -> Self {
        if hubs.is_empty() {
            return Self::plain("Needs a hub");
        }
        let on: Vec<&HubWeb> = hubs.iter().filter(|hub| hub.is_on()).collect();
        match on.len() {
            0 => {}
            1 => return Self::toned(on[0].label(), Tone::Success),
            n => return Self::toned(format!("On for {n} hubs"), Tone::Success),
        }
        if hubs.iter().all(|hub| *hub == HubWeb::Unreachable) {
            return Self::toned(HubWeb::Unreachable.label(), Tone::Neutral);
        }
        if hubs.contains(&HubWeb::Asking) {
            return Self::plain("");
        }
        if let [HubWeb::Failed(why)] = hubs {
            return Self::toned(why.clone(), Tone::Warning);
        }
        Self::not_set_up()
    }
}

impl Summary {
    /// The Personal agent's, on the hub the person's agent lives on: "On", "On · waiting"
    /// while none runs, "Off", "Needs a hub" with none, or why the hub could not be asked.
    /// Empty while it is asked.
    pub fn personal_agent(hub: bool, agent: Option<&Result<PersonalAgent, String>>) -> Self {
        match (hub, agent) {
            (false, _) => Self::plain("Needs a hub"),
            (true, None) => Self::plain(""),
            (true, Some(Err(why))) => Self::toned(why.clone(), Tone::Warning),
            (true, Some(Ok(agent))) if !agent.enabled => Self {
                set_up: true,
                ..Self::plain("Off")
            },
            (true, Some(Ok(agent))) if agent.waiting.is_some() => {
                Self::toned("On · waiting", Tone::Warning)
            }
            (true, Some(Ok(_))) => Self::toned("On", Tone::Success),
        }
    }

    /// Scheduled jobs', from how it stands on each hub: "On", "On for 2 hubs",
    /// "Off", "Can’t reach", or "Needs a hub" with none.
    pub fn jobs(hubs: &[HubJobs]) -> Self {
        if hubs.is_empty() {
            return Self::plain("Needs a hub");
        }
        let on: Vec<&HubJobs> = hubs.iter().filter(|hub| hub.is_on()).collect();
        match on.len() {
            0 => {}
            1 => return Self::toned(on[0].label(), Tone::Success),
            n => return Self::toned(format!("On for {n} hubs"), Tone::Success),
        }
        if hubs.iter().all(|hub| *hub == HubJobs::Unreachable) {
            return Self::toned(HubJobs::Unreachable.label(), Tone::Neutral);
        }
        if hubs.contains(&HubJobs::Asking) {
            return Self::plain("");
        }
        if let [HubJobs::Failed(why)] = hubs {
            return Self::toned(why.clone(), Tone::Warning);
        }
        Self {
            set_up: true,
            ..Self::plain("Off")
        }
    }
}

impl Summary {
    /// Basecamp's or Jira's, from how it stands on each hub: "On", "On · Last check failed",
    /// "On for 2 hubs", "Off", "Can’t reach", or "Needs a hub" with none.
    pub fn tracker(hubs: &[HubTracker]) -> Self {
        if hubs.is_empty() {
            return Self::plain("Needs a hub");
        }
        let on: Vec<&HubTracker> = hubs.iter().filter(|hub| hub.is_on()).collect();
        match on.as_slice() {
            [] => {}
            [one] => {
                return Self {
                    text: one.label(),
                    tone: one.tone(),
                    set_up: false,
                };
            }
            many => {
                let tone = if many.iter().all(|hub| **hub == HubTracker::On) {
                    Tone::Success
                } else {
                    Tone::Warning
                };
                return Self::toned(format!("On for {} hubs", many.len()), tone);
            }
        }
        if hubs.iter().all(|hub| *hub == HubTracker::Unreachable) {
            return Self::toned(HubTracker::Unreachable.label(), Tone::Neutral);
        }
        if hubs.contains(&HubTracker::Asking) {
            return Self::plain("");
        }
        if let [HubTracker::Failed(why)] = hubs {
            return Self::toned(why.clone(), Tone::Warning);
        }
        Self {
            set_up: true,
            ..Self::plain("Off")
        }
    }
}

/// A hub this device owns or is a member of, and how a tracker stands on it.
#[derive(Clone, Debug, PartialEq)]
struct TrackerHub {
    hub: HostId,
    name: String,
    state: HubTracker,
}

/// How Scheduled jobs stands on a hub, for Integrations. A hub this device is not connected to
/// can't be reached, steadily, whatever was last read of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubJobs {
    Asking,
    On,
    Off,
    Unreachable,
    Failed(String),
}

impl HubJobs {
    fn of(hub: &Machine, jobs: Option<&Result<ScheduledJobs, String>>) -> Self {
        if matches!(hub.connection, ConnectionState::Disconnected { .. }) {
            return Self::Unreachable;
        }
        match jobs {
            None => Self::Asking,
            Some(Err(why)) => Self::Failed(why.clone()),
            Some(Ok(jobs)) if jobs.enabled => Self::On,
            Some(Ok(_)) => Self::Off,
        }
    }

    fn is_on(&self) -> bool {
        *self == Self::On
    }

    /// "On", "Off", "Can’t reach", or why it couldn't be read.
    pub fn label(&self) -> String {
        match self {
            Self::Asking => String::new(),
            Self::On => "On".to_owned(),
            Self::Off => "Off".to_owned(),
            Self::Unreachable => "Can’t reach".to_owned(),
            Self::Failed(why) => why.clone(),
        }
    }

    fn tone(&self) -> Option<Tone> {
        match self {
            Self::Failed(_) => Some(Tone::Warning),
            Self::On => Some(Tone::Success),
            Self::Unreachable => Some(Tone::Neutral),
            Self::Asking | Self::Off => None,
        }
    }
}

/// A hub this device owns or is a member of, and how Scheduled jobs stands on it.
#[derive(Clone, Debug, PartialEq)]
struct JobsHub {
    hub: HostId,
    name: String,
    owned: bool,
    state: HubJobs,
}

/// A bot connection's tone: its dot's colour.
fn state_tone(state: BotState) -> Tone {
    match state {
        BotState::Connected => Tone::Success,
        BotState::Connecting => Tone::Info,
        BotState::WaitingForHub | BotState::Unknown => Tone::Neutral,
        BotState::TokenRejected | BotState::Unsupported => Tone::Danger,
    }
}

/// How an owned hub's web artifacts stand, for Integrations. A hub this device is not
/// connected to can't be reached, steadily, whatever was last read of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubWeb {
    Asking,
    /// On, with the public URL's host.
    On(Option<String>),
    Off,
    Unreachable,
    /// Its herder is too old to serve them: it is not listed.
    TooOld,
    Failed(String),
}

impl HubWeb {
    fn of(hub: &Machine, web: Option<&Result<WebArtifacts, String>>) -> Self {
        if matches!(hub.connection, ConnectionState::Disconnected { .. }) {
            return Self::Unreachable;
        }
        match web {
            None => Self::Asking,
            Some(Err(why)) if why == crate::app::NEWER_HERDER => Self::TooOld,
            Some(Err(why)) => Self::Failed(why.clone()),
            Some(Ok(web)) if web.settings.enabled => {
                Self::On(web.settings.public_url.as_deref().map(url_host))
            }
            Some(Ok(_)) => Self::Off,
        }
    }

    fn is_on(&self) -> bool {
        matches!(self, Self::On(_))
    }

    /// "On · herder.example.com", "Off", "Can’t reach", or why they couldn't be read.
    pub fn label(&self) -> String {
        match self {
            Self::Asking => String::new(),
            Self::On(Some(host)) => format!("On · {host}"),
            Self::On(None) => "On".to_owned(),
            Self::Off => "Off".to_owned(),
            Self::Unreachable => "Can’t reach".to_owned(),
            Self::TooOld => crate::app::NEWER_HERDER.to_owned(),
            Self::Failed(why) => why.clone(),
        }
    }

    fn tone(&self) -> Option<Tone> {
        match self {
            Self::On(_) => Some(Tone::Success),
            Self::Unreachable => Some(Tone::Neutral),
            Self::Failed(_) => Some(Tone::Warning),
            Self::Asking | Self::Off | Self::TooOld => None,
        }
    }
}

/// A public URL's host, "herder.example.com", or the URL as written when it has none.
fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if host.is_empty() {
        url.to_owned()
    } else {
        host.to_owned()
    }
}

/// An owned hub and how its web artifacts stand.
#[derive(Clone, Debug, PartialEq)]
struct WebHub {
    hub: HostId,
    name: String,
    state: HubWeb,
}

/// The groups of `page`, which a preferences page keeps deep inside, to remove them.
fn groups_of(page: &adw::PreferencesPage) -> Vec<adw::PreferencesGroup> {
    fn walk(widget: &gtk::Widget, out: &mut Vec<adw::PreferencesGroup>) {
        if let Some(group) = widget.downcast_ref::<adw::PreferencesGroup>() {
            out.push(group.clone());
            return;
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            walk(&widget, out);
            child = widget.next_sibling();
        }
    }
    let mut found = Vec::new();
    let mut child = page.first_child();
    while let Some(widget) = child {
        walk(&widget, &mut found);
        child = widget.next_sibling();
    }
    found
}

/// An integration's row: its tile, name and one line on every instance of it; Set up when it
/// has none, else a chevron, opening its page with `open`.
fn integration_row(
    name: &str,
    tile: &gtk::Widget,
    summary: &Summary,
    can_set_up: bool,
    set_up: impl Fn(&gtk::Button) + 'static,
    open: Option<Box<dyn Fn()>>,
) -> adw::ActionRow {
    let button = summary.set_up.then(|| {
        let button = crate::design::button("Set up", crate::design::Kind::Secondary);
        button.set_valign(gtk::Align::Center);
        button.set_sensitive(can_set_up);
        button.connect_clicked(move |button| set_up(button));
        button.upcast::<gtk::Widget>()
    });
    let opens = !summary.set_up && open.is_some();
    let row = crate::design::status_row(
        name,
        &summary.text,
        summary.tone,
        Some(tile),
        button.as_slice(),
        opens,
    );
    if let Some(open) = open.filter(|_| opens) {
        row.connect_activated(move |_| open());
    }
    row
}

/// Shows a refusal over the window.
pub type Toast = Rc<dyn Fn(&str)>;

/// What Integrations draws: what each row says.
#[derive(PartialEq)]
struct Drawn {
    slack: Summary,
    telegram: Summary,
    web: Summary,
    jobs: Summary,
    /// Basecamp's, then Jira's.
    trackers: [Summary; 2],
    /// Whether an owner of a hub, to turn its Scheduled jobs on.
    owns_hub: bool,
    agent: Summary,
    /// Whether an owner of the hub the person's agent lives on, to turn it on.
    owns_agent_hub: bool,
    /// Whether a machine of this device's could run a bot, for Set up.
    can_add: bool,
}

/// The page over Integrations' list that lists instances of one integration: a kind's bots, or
/// the owned hubs' web artifacts.
#[derive(Clone)]
enum Listing {
    Bots(BotKind),
    Hubs,
    /// The hubs' Scheduled jobs.
    JobHubs,
    /// The hubs a tracker may be on.
    TrackerHubs(Tracker),
}

/// Integrations, with the pages it opens. Cheap to clone.
// screen: integrations
#[derive(Clone)]
pub struct IntegrationsPage {
    nav: adw::NavigationView,
    page: adw::PreferencesPage,
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    machines: Vec<Machine>,
    /// The machines seen to be hubs since the app opened. A hub with no hosts says it is one
    /// only by what a live connection sends (`Machine::hub`), which goes with each drop and
    /// each reconnect: Integrations reads this, not to drop a hub's row and add it back as its
    /// connection retries.
    known_hubs: HashSet<HostId>,
    bots: HashMap<HostId, MachineBots>,
    sender: Option<Sender>,
    /// What the page draws, as last drawn.
    drawn: Option<Drawn>,
    /// Each owned hub's web artifacts, as last asked while connected; `None` while asking.
    web: HashMap<HostId, Option<Result<WebArtifacts, String>>>,
    /// Each hub's Scheduled jobs, as last asked while connected; `None` while asking.
    jobs: HashMap<HostId, Option<Result<ScheduledJobs, String>>>,
    /// How each tracker stands on each hub, as last asked while connected; `None` while
    /// asking.
    trackers: HashMap<(HostId, Tracker), Option<Result<TrackerIntegration, String>>>,
    /// Opens an address in the browser: where a tracker's sign-in starts.
    open_url: Option<crate::trackers::OpenUrl>,
    /// Opens a session in the window: a job's run, from its page.
    open_session: Option<crate::jobs::OpenSession>,
    /// The person's agent on the hub it lives on, as that hub last answered; `None` while
    /// asking.
    agent: Option<(HostId, Option<Result<PersonalAgent, String>>)>,
    /// Told each answer about the person's agent, so the pinned row follows.
    on_agent: Option<Rc<dyn Fn(PersonalAgent)>>,
    /// Opens a machine's page, from the 24/7 machines.
    open_machine: Option<crate::always_on::OpenMachine>,
    groups: Vec<adw::PreferencesGroup>,
    /// The listing open over Integrations, the page its groups go in, and its navigation page.
    listing: Option<(Listing, adw::PreferencesPage, adw::NavigationPage)>,
    /// The bot whose page is open, and the page its groups go in.
    open: Option<(HostId, BotId, adw::PreferencesPage)>,
    /// Why the last change to the open bot failed.
    error: Option<String>,
    /// What each bot remembers, as last asked.
    memory: HashMap<(HostId, BotId), crate::bots::Facts>,
    toast: Option<Toast>,
}

impl State {
    /// The owned hubs whose web artifacts Integrations lists, each seen to be a hub once.
    fn hubs(&self) -> Vec<&Machine> {
        self.machines
            .iter()
            .filter(|m| {
                (is_hub(m) || self.known_hubs.contains(&m.host_id)) && m.role == Some(Role::Owner)
            })
            .collect()
    }

    /// The hubs whose Scheduled jobs Integrations lists: those this device owns or is a member
    /// of, each seen to be a hub once. Members see how it stands; only owners change it.
    fn member_hubs(&self) -> Vec<&Machine> {
        self.machines
            .iter()
            .filter(|m| (is_hub(m) || self.known_hubs.contains(&m.host_id)) && m.role.is_some())
            .collect()
    }

    /// Each hub with how Scheduled jobs stands on it.
    fn jobs_hubs(&self) -> Vec<JobsHub> {
        self.member_hubs()
            .into_iter()
            .map(|hub| JobsHub {
                hub: hub.host_id.clone(),
                name: hub.name.clone(),
                owned: hub.role == Some(Role::Owner),
                state: HubJobs::of(hub, self.jobs.get(&hub.host_id).and_then(Option::as_ref)),
            })
            .collect()
    }

    /// Each hub with how `tracker` stands on it, but those whose herder is too old for it.
    fn tracker_hubs(&self, tracker: Tracker) -> Vec<TrackerHub> {
        self.member_hubs()
            .into_iter()
            .map(|hub| TrackerHub {
                hub: hub.host_id.clone(),
                name: hub.name.clone(),
                state: HubTracker::of(
                    hub,
                    self.trackers
                        .get(&(hub.host_id.clone(), tracker))
                        .and_then(Option::as_ref),
                ),
            })
            .filter(|hub| hub.state != HubTracker::TooOld)
            .collect()
    }

    /// The Personal agent's row, on the hub the person's agent lives on.
    fn agent_summary(&self) -> Summary {
        let hub = crate::personal_agent::hub(&self.machines);
        let agent = self
            .agent
            .as_ref()
            .filter(|(asked, _)| hub.is_some_and(|hub| hub.host_id == *asked))
            .and_then(|(_, agent)| agent.as_ref());
        Summary::personal_agent(hub.is_some(), agent)
    }

    /// Each owned hub with how its web artifacts stand, but those whose herder is too old to
    /// serve them: Integrations lists what the fleet can use, not each machine that can't.
    fn web_hubs(&self) -> Vec<WebHub> {
        self.hubs()
            .into_iter()
            .map(|hub| WebHub {
                hub: hub.host_id.clone(),
                name: hub.name.clone(),
                state: HubWeb::of(hub, self.web.get(&hub.host_id).and_then(Option::as_ref)),
            })
            .filter(|hub| hub.state != HubWeb::TooOld)
            .collect()
    }

    /// The bots, whether a machine is still being asked, and why machines could not list
    /// theirs.
    fn bots(&self) -> (Vec<InstalledBot>, bool, Vec<String>) {
        let installed = installed(&self.machines, &self.bots);
        let asking = self.bots.values().any(|b| b.bots.is_none());
        let notes = bot_machines(&self.machines)
            .iter()
            .filter_map(|m| match self.bots.get(&m.host_id)?.bots.as_ref()? {
                Err(why) => Some(format!("{}: {why}", m.name)),
                Ok(_) => None,
            })
            .collect();
        (installed, asking, notes)
    }
}

impl IntegrationsPage {
    pub fn new() -> Self {
        // Just its name: each row says how its integration stands.
        let title = gtk::Label::builder()
            .label("Integrations")
            .xalign(0.0)
            .build();
        title.add_css_class("page-title");
        let header = adw::HeaderBar::builder().show_title(false).build();
        header.pack_start(&title);
        let page = adw::PreferencesPage::new();
        let root = adw::ToolbarView::new();
        root.add_top_bar(&header);
        root.set_content(Some(&page));
        let nav = adw::NavigationView::new();
        nav.add(
            &adw::NavigationPage::builder()
                .title("Integrations")
                .tag("integrations")
                .child(&root)
                .build(),
        );
        let this = Self {
            nav,
            page,
            state: Rc::default(),
        };
        let shown = this.clone();
        this.nav.connect_map(move |_| shown.reload());
        let closed = this.clone();
        this.nav.connect_popped(move |nav, _| {
            let tag = nav.visible_page().and_then(|page| page.tag());
            let mut state = closed.state.borrow_mut();
            state.open = None;
            if tag.as_deref() == Some("integrations") {
                state.listing = None;
            }
        });
        // Statuses change with no event, so they are asked again while the page shows.
        let polled = this.clone();
        glib::timeout_add_local(Duration::from_secs(5), move || {
            if polled.nav.is_mapped() {
                polled.reload_status();
            }
            glib::ControlFlow::Continue
        });
        this
    }

    pub fn widget(&self) -> &adw::NavigationView {
        &self.nav
    }

    pub fn set_sender(&self, sender: Sender) {
        self.state.borrow_mut().sender = Some(sender);
    }

    /// Where a change's refusal shows.
    pub fn set_toast(&self, toast: Toast) {
        self.state.borrow_mut().toast = Some(toast);
    }

    pub fn pop_to_root(&self) {
        self.nav.pop_to_tag("integrations");
    }

    /// Takes the machines: asks those newly listable for their bots, and the owned hubs newly
    /// connected for their web artifacts, while the page shows; drops the rest. A hub this
    /// device can't reach is asked once it connects again.
    pub fn show(&self, machines: &[Machine]) {
        if self.state.borrow().machines == machines {
            return;
        }
        let listed: Vec<HostId> = bot_machines(machines)
            .iter()
            .map(|m| m.host_id.clone())
            .collect();
        let (fresh, fresh_hubs, fresh_jobs): (Vec<HostId>, Vec<HostId>, Vec<HostId>) = {
            let mut state = self.state.borrow_mut();
            state.machines = machines.to_vec();
            let hubs: Vec<HostId> = machines
                .iter()
                .filter(|m| is_hub(m))
                .map(|m| m.host_id.clone())
                .collect();
            state.known_hubs.extend(hubs);
            let connected: Vec<HostId> = state
                .hubs()
                .iter()
                .filter(|m| m.connection == ConnectionState::Connected)
                .map(|m| m.host_id.clone())
                .collect();
            let joined: Vec<HostId> = state
                .member_hubs()
                .iter()
                .filter(|m| m.connection == ConnectionState::Connected)
                .map(|m| m.host_id.clone())
                .collect();
            state.bots.retain(|host_id, _| listed.contains(host_id));
            state.web.retain(|hub, _| connected.contains(hub));
            state.jobs.retain(|hub, _| joined.contains(hub));
            state.trackers.retain(|(hub, _), _| joined.contains(hub));
            (
                listed
                    .into_iter()
                    .filter(|host_id| !state.bots.contains_key(host_id))
                    .collect(),
                connected
                    .into_iter()
                    .filter(|hub| !state.web.contains_key(hub))
                    .collect(),
                joined
                    .into_iter()
                    .filter(|hub| !state.jobs.contains_key(hub))
                    .collect(),
            )
        };
        // Asked only while Integrations shows, as the Mac app does.
        if self.nav.is_mapped() {
            self.ask_agent(false);
            for host_id in fresh {
                self.ask_bots(&host_id);
            }
            for hub in fresh_hubs {
                self.ask_web(&hub);
            }
            for hub in fresh_jobs {
                self.ask_jobs(&hub);
                self.ask_trackers(&hub);
            }
        }
        self.redraw();
    }

    /// Asks every machine whose bots this device lists for them again, and every owned hub
    /// it is connected to for its web artifacts.
    pub fn reload(&self) {
        let (hosts, hubs, joined): (Vec<HostId>, Vec<HostId>, Vec<HostId>) = {
            let state = self.state.borrow();
            (
                bot_machines(&state.machines)
                    .iter()
                    .map(|m| m.host_id.clone())
                    .collect(),
                state
                    .hubs()
                    .iter()
                    .filter(|m| m.connection == ConnectionState::Connected)
                    .map(|m| m.host_id.clone())
                    .collect(),
                state
                    .member_hubs()
                    .iter()
                    .filter(|m| m.connection == ConnectionState::Connected)
                    .map(|m| m.host_id.clone())
                    .collect(),
            )
        };
        for host_id in hosts {
            self.ask_bots(&host_id);
        }
        for hub in hubs {
            self.ask_web(&hub);
        }
        for hub in joined {
            self.ask_jobs(&hub);
            self.ask_trackers(&hub);
        }
        self.ask_agent(true);
    }

    /// Asks the hub the person's agent lives on how the agent stands, for its row: `again`, or
    /// when that hub was not asked yet.
    fn ask_agent(&self, again: bool) {
        let hub =
            crate::personal_agent::hub(&self.state.borrow().machines).map(|h| h.host_id.clone());
        let Some(hub) = hub else {
            self.state.borrow_mut().agent = None;
            return;
        };
        {
            let mut state = self.state.borrow_mut();
            let asked = state.agent.as_ref().is_some_and(|(h, _)| *h == hub);
            if asked && !again {
                return;
            }
            if !asked {
                state.agent = Some((hub.clone(), None));
            }
        }
        let Some(reply) = self.send(&hub, CommandBody::GetPersonalAgent) else {
            return;
        };
        let page = self.clone();
        glib::spawn_future_local(async move {
            let agent = match reply.await {
                Ok(CommandResult::PersonalAgent { agent }) => Ok(agent),
                Ok(other) => Err(format!("The hub answered {other:?}")),
                Err(err) => Err(err),
            };
            page.took_agent(&hub, agent);
        });
    }

    /// Takes what `hub` said of the person's agent, for the row and the pinned agent.
    fn took_agent(&self, hub: &HostId, agent: Result<PersonalAgent, String>) {
        let on_agent = self.state.borrow().on_agent.clone();
        if let (Ok(agent), Some(on_agent)) = (&agent, on_agent) {
            on_agent(agent.clone());
        }
        self.state.borrow_mut().agent = Some((hub.clone(), Some(agent)));
        self.redraw();
    }

    /// What is told each answer about the person's agent: the window, for its pinned row.
    pub fn set_on_agent(&self, on_agent: Rc<dyn Fn(PersonalAgent)>) {
        self.state.borrow_mut().on_agent = Some(on_agent);
    }

    /// What opens a machine's page, for the 24/7 machines.
    pub fn set_open_machine(&self, open: crate::always_on::OpenMachine) {
        self.state.borrow_mut().open_machine = Some(open);
    }

    /// Opens the Personal agent over Integrations, as its row does: on the hub the person's
    /// agent lives on.
    pub fn open_personal_agent(&self) {
        let (machines, sender, open_machine) = {
            let state = self.state.borrow();
            (
                state.machines.clone(),
                state.sender.clone(),
                state.open_machine.clone(),
            )
        };
        let (Some(hub), Some(sender)) = (crate::personal_agent::hub(&machines), sender) else {
            return;
        };
        self.pop_to_root();
        let page = self.clone();
        let hub_id = hub.host_id.clone();
        let on_agent: Rc<dyn Fn(PersonalAgent)> = Rc::new(move |agent: PersonalAgent| {
            page.took_agent(&hub_id, Ok(agent));
        });
        crate::personal_agent::IntegrationPage::open(
            &self.nav,
            hub,
            &machines,
            sender,
            Some(on_agent),
            open_machine,
        );
    }

    /// Asks `hub` how its Scheduled jobs stands, for its row.
    pub(crate) fn ask_jobs(&self, hub: &HostId) {
        self.state
            .borrow_mut()
            .jobs
            .entry(hub.clone())
            .or_insert(None);
        let Some(reply) = self.send(hub, CommandBody::GetScheduledJobs) else {
            return;
        };
        let page = self.clone();
        let hub = hub.clone();
        glib::spawn_future_local(async move {
            let jobs = match reply.await {
                Ok(CommandResult::ScheduledJobs { integration }) => Ok(integration),
                Ok(other) => Err(format!("The hub answered {other:?}")),
                Err(err) => Err(err),
            };
            page.state.borrow_mut().jobs.insert(hub, Some(jobs));
            page.redraw();
        });
    }

    /// Asks `hub` how each tracker stands on it, for their rows.
    pub(crate) fn ask_trackers(&self, hub: &HostId) {
        for tracker in crate::trackers::TRACKERS {
            self.state
                .borrow_mut()
                .trackers
                .entry((hub.clone(), tracker))
                .or_insert(None);
            let Some(reply) = self.send(hub, CommandBody::GetTrackerIntegration { tracker }) else {
                return;
            };
            let page = self.clone();
            let hub = hub.clone();
            glib::spawn_future_local(async move {
                let read = match reply.await {
                    Ok(CommandResult::TrackerIntegration { integration }) => Ok(integration),
                    Ok(other) => Err(format!("The hub answered {other:?}")),
                    Err(err) => Err(err),
                };
                page.state
                    .borrow_mut()
                    .trackers
                    .insert((hub, tracker), Some(read));
                page.redraw();
            });
        }
    }

    /// What opens an address in the browser, in place of the desktop's, for tests.
    #[cfg(test)]
    pub fn set_open_url(&self, open: crate::trackers::OpenUrl) {
        self.state.borrow_mut().open_url = Some(open);
    }

    /// Opens a tracker, as its row does: the one hub's page, or the list of several.
    // screen: tracker-hubs
    pub fn open_tracker(&self, tracker: Tracker) {
        let hubs = self.state.borrow().tracker_hubs(tracker);
        match hubs.as_slice() {
            [] => {}
            [hub] => self.open_tracker_on(&hub.hub, tracker),
            _ => self.open_listing(Listing::TrackerHubs(tracker)),
        }
    }

    /// Opens `tracker` on `hub` over Integrations, or over its list of hubs.
    pub fn open_tracker_on(&self, hub: &HostId, tracker: Tracker) {
        let (machine, sender, open_url, listed) = {
            let state = self.state.borrow();
            (
                state.machines.iter().find(|m| &m.host_id == hub).cloned(),
                state.sender.clone(),
                state.open_url.clone(),
                matches!(state.listing, Some((Listing::TrackerHubs(t), ..)) if t == tracker),
            )
        };
        let (Some(machine), Some(sender)) = (machine, sender) else {
            return;
        };
        if !listed {
            self.pop_to_root();
        }
        let nav = self.nav.clone();
        let open_url = open_url.unwrap_or_else(|| {
            let nav = nav.clone();
            Rc::new(move |url: &str| {
                let window = nav.root().and_downcast::<gtk::Window>();
                gtk::UriLauncher::new(url).launch(
                    window.as_ref(),
                    gtk::gio::Cancellable::NONE,
                    |_| {},
                );
            })
        });
        crate::trackers::TrackerPage::open(crate::trackers::Context {
            hub: hub.clone(),
            hub_name: machine.name.clone(),
            tracker,
            sender,
            owned: machine.role == Some(Role::Owner),
            nav,
            open_url,
        });
    }

    /// What opens a session in the window, for a job's runs.
    pub fn set_open_session(&self, open: crate::jobs::OpenSession) {
        self.state.borrow_mut().open_session = Some(open);
    }

    /// Opens Scheduled jobs, as its row does: the one hub's, or the list of several.
    // screen: scheduled-jobs-hubs
    pub fn open_scheduled_jobs(&self) {
        let hubs = self.state.borrow().jobs_hubs();
        match hubs.as_slice() {
            [] => {}
            [hub] => self.open_jobs(&hub.hub),
            _ => self.open_listing(Listing::JobHubs),
        }
    }

    /// Opens the Scheduled jobs of `hub` over Integrations, or over its list of hubs.
    pub fn open_jobs(&self, hub: &HostId) {
        let (machines, sender, open_session, listed) = {
            let state = self.state.borrow();
            (
                state.machines.clone(),
                state.sender.clone(),
                state.open_session.clone(),
                matches!(state.listing, Some((Listing::JobHubs, ..))),
            )
        };
        let Some(sender) = sender else {
            return;
        };
        let open_session = open_session
            .unwrap_or_else(|| Rc::new(|_: &HostId, _: &herder_protocol::SessionId| {}));
        let open_machine = self.state.borrow().open_machine.clone();
        let Some(context) = crate::jobs::Context::of(
            &machines,
            hub,
            sender,
            self.nav.clone(),
            open_session,
            open_machine,
        ) else {
            return;
        };
        if !listed {
            self.pop_to_root();
        }
        crate::jobs::JobsPage::open(context);
    }

    /// Asks `hub` how its web artifacts stand, for its row.
    pub(crate) fn ask_web(&self, hub: &HostId) {
        self.state
            .borrow_mut()
            .web
            .entry(hub.clone())
            .or_insert(None);
        let Some(reply) = self.send(hub, CommandBody::GetWebArtifacts) else {
            return;
        };
        let page = self.clone();
        let hub = hub.clone();
        glib::spawn_future_local(async move {
            let web = match reply.await {
                Ok(CommandResult::WebArtifacts { web_artifacts }) => Ok(*web_artifacts),
                Ok(other) => Err(format!("The hub answered {other:?}")),
                Err(err) => Err(err),
            };
            page.state.borrow_mut().web.insert(hub, Some(web));
            page.redraw();
        });
    }

    /// Shows `message` over the window.
    pub(crate) fn toast(&self, message: &str) {
        let toast = self.state.borrow().toast.clone();
        if let Some(toast) = toast {
            toast(message);
        }
    }

    /// Opens web artifacts, as their row does: the one owned hub's settings, or the list of
    /// several.
    // screen: web-artifact-hubs
    pub fn open_web(&self) {
        let hubs = self.state.borrow().web_hubs();
        match hubs.as_slice() {
            [] => {}
            [hub] => self.open_web_artifacts(&hub.hub),
            _ => self.open_listing(Listing::Hubs),
        }
    }

    /// Opens the web artifacts of `hub` over Integrations.
    pub fn open_web_artifacts(&self, hub: &HostId) {
        let name = self.machine_name(hub);
        self.pop_to_root();
        crate::web_artifacts::WebArtifactsPage::open(self, &self.nav, hub, &name);
    }

    /// Opens Slack's or Telegram's bots over Integrations.
    // screen: integration-bots
    pub fn open_bots(&self, kind: BotKind) {
        self.open_listing(Listing::Bots(kind));
    }

    fn open_listing(&self, listing: Listing) {
        let page = adw::PreferencesPage::new();
        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let title = match listing {
            Listing::Bots(kind) => {
                let add = crate::design::button("Add", crate::design::Kind::Secondary);
                add.set_sensitive(!bot_machines(&self.state.borrow().machines).is_empty());
                let page = self.clone();
                add.connect_clicked(move |button| page.add_bot(button, kind));
                header.pack_end(&add);
                kind_label(kind)
            }
            Listing::Hubs => "Web artifacts",
            Listing::JobHubs => "Scheduled jobs",
            Listing::TrackerHubs(tracker) => crate::trackers::name(tracker),
        };
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        self.pop_to_root();
        // No tag: one being popped stays in the view until its transition ends, and a tag
        // names one page only.
        let shown = adw::NavigationPage::builder()
            .title(title)
            .child(&view)
            .build();
        self.nav.push(&shown);
        self.state.borrow_mut().listing = Some((listing, page, shown));
        self.redraw_listing();
    }

    fn reload_status(&self) {
        let hosts: Vec<HostId> = self.state.borrow().bots.keys().cloned().collect();
        for host_id in hosts {
            self.ask_status(&host_id);
        }
    }

    pub(crate) fn send(
        &self,
        host_id: &HostId,
        command: CommandBody,
    ) -> Option<crate::session_view::Reply> {
        let sender = self.state.borrow().sender.clone()?;
        Some(sender(host_id.clone(), command))
    }

    /// Asks `host_id` for its bots, then how each one's connection stands.
    fn ask_bots(&self, host_id: &HostId) {
        self.state
            .borrow_mut()
            .bots
            .entry(host_id.clone())
            .or_default();
        let Some(reply) = self.send(host_id, CommandBody::ListBots) else {
            return;
        };
        let page = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let bots = match reply.await {
                Ok(CommandResult::Bots { bots }) => Ok(bots),
                Ok(other) => Err(format!("The machine answered {other:?}")),
                Err(err) => Err(err),
            };
            let listed = bots.is_ok();
            if let Some(entry) = page.state.borrow_mut().bots.get_mut(&host_id) {
                entry.bots = Some(bots);
            }
            page.redraw();
            if listed {
                page.ask_status(&host_id);
                page.ask_hub(&host_id);
            }
        });
    }

    /// Asks `host_id` which hub it is linked to, which changes what its bots do.
    fn ask_hub(&self, host_id: &HostId) {
        let Some(reply) = self.send(host_id, CommandBody::GetHubLink) else {
            return;
        };
        let page = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            let hub = match reply.await {
                Ok(CommandResult::HubLink { hub, .. }) => hub,
                _ => None,
            };
            if let Some(entry) = page.state.borrow_mut().bots.get_mut(&host_id) {
                entry.hub = hub;
            }
            page.redraw();
        });
    }

    /// The name of the hub `machine`'s bots are linked to, when it is linked to one: the
    /// paired hub's, else its address.
    fn hub_of(&self, machine: &HostId) -> Option<String> {
        let state = self.state.borrow();
        let hub = state.bots.get(machine)?.hub.as_ref()?;
        let paired = state
            .machines
            .iter()
            .find(|m| m.fingerprint.eq_ignore_ascii_case(&hub.fingerprint));
        Some(paired.map_or_else(|| hub.address.clone(), |m| m.name.clone()))
    }

    fn ask_status(&self, host_id: &HostId) {
        let Some(reply) = self.send(host_id, CommandBody::GetBotStatus) else {
            return;
        };
        let page = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            if let Ok(CommandResult::BotStatus { bots }) = reply.await
                && let Some(entry) = page.state.borrow_mut().bots.get_mut(&host_id)
            {
                entry.statuses = bots
                    .into_iter()
                    .map(|status| (status.bot_id.clone(), status))
                    .collect();
            }
            page.redraw();
        });
    }

    /// Redraws the list, and the listing and bot's page open over it, when what they show
    /// changed.
    fn redraw(&self) {
        let drawn = {
            let state = self.state.borrow();
            let (installed, asking, notes) = state.bots();
            let failed = !notes.is_empty();
            Drawn {
                slack: Summary::bots(&installed, BotKind::Slack, asking, failed),
                telegram: Summary::bots(&installed, BotKind::Telegram, asking, failed),
                web: Summary::web(
                    &state
                        .web_hubs()
                        .into_iter()
                        .map(|hub| hub.state)
                        .collect::<Vec<_>>(),
                ),
                jobs: Summary::jobs(
                    &state
                        .jobs_hubs()
                        .into_iter()
                        .map(|hub| hub.state)
                        .collect::<Vec<_>>(),
                ),
                trackers: crate::trackers::TRACKERS.map(|tracker| {
                    Summary::tracker(
                        &state
                            .tracker_hubs(tracker)
                            .into_iter()
                            .map(|hub| hub.state)
                            .collect::<Vec<_>>(),
                    )
                }),
                owns_hub: state.jobs_hubs().iter().any(|hub| hub.owned),
                agent: state.agent_summary(),
                owns_agent_hub: crate::personal_agent::hub(&state.machines)
                    .is_some_and(|hub| hub.role == Some(Role::Owner)),
                can_add: !bot_machines(&state.machines).is_empty(),
            }
        };
        self.redraw_listing();
        self.redraw_open();
        if self.state.borrow().drawn.as_ref() == Some(&drawn) {
            return;
        }
        self.draw(&drawn);
        self.state.borrow_mut().drawn = Some(drawn);
    }

    /// One group: Slack, Telegram and web artifacts, then what is coming soon.
    fn draw(&self, drawn: &Drawn) {
        let groups = std::mem::take(&mut self.state.borrow_mut().groups);
        for group in groups {
            self.page.remove(&group);
        }
        let group = adw::PreferencesGroup::new();
        for (kind, summary) in [
            (BotKind::Slack, &drawn.slack),
            (BotKind::Telegram, &drawn.telegram),
        ] {
            let page = self.clone();
            let opened = self.clone();
            group.add(&integration_row(
                kind_label(kind),
                &logo(kind_logo(kind), 34),
                summary,
                drawn.can_add,
                move |button| page.add_bot(button, kind),
                Some(Box::new(move || opened.open_bots(kind))),
            ));
        }
        let page = self.clone();
        let opened = self.clone();
        let has_hubs = drawn.web.text != "Needs a hub";
        group.add(&integration_row(
            "Web artifacts",
            &tile(None, "herder-link-symbolic", 34),
            &drawn.web,
            has_hubs,
            move |_| page.open_web(),
            has_hubs.then(|| Box::new(move || opened.open_web()) as Box<dyn Fn()>),
        ));
        let page = self.clone();
        let opened = self.clone();
        let has_hubs = drawn.jobs.text != "Needs a hub";
        group.add(&integration_row(
            "Scheduled jobs",
            &tile(None, "alarm-symbolic", 34),
            &drawn.jobs,
            drawn.owns_hub,
            move |_| page.open_scheduled_jobs(),
            has_hubs.then(|| Box::new(move || opened.open_scheduled_jobs()) as Box<dyn Fn()>),
        ));
        for (tracker, summary) in crate::trackers::TRACKERS.iter().zip(&drawn.trackers) {
            let tracker = *tracker;
            let page = self.clone();
            let opened = self.clone();
            let has_hubs = summary.text != "Needs a hub";
            group.add(&integration_row(
                crate::trackers::name(tracker),
                &logo(Some(crate::trackers::logo(tracker)), 34),
                summary,
                drawn.owns_hub,
                move |_| page.open_tracker(tracker),
                has_hubs.then(|| Box::new(move || opened.open_tracker(tracker)) as Box<dyn Fn()>),
            ));
        }
        let page = self.clone();
        let opened = self.clone();
        let has_hub = drawn.agent.text != "Needs a hub";
        group.add(&integration_row(
            "Personal agent",
            &tile(None, "avatar-default-symbolic", 34),
            &drawn.agent,
            drawn.owns_agent_hub,
            move |_| page.open_personal_agent(),
            has_hub.then(|| Box::new(move || opened.open_personal_agent()) as Box<dyn Fn()>),
        ));
        // The rest of the catalog is not ready: its names, in one quiet line.
        let soon: Vec<String> = CATALOG
            .iter()
            .filter(|i| i.installs.is_none())
            .map(|i| i.name.to_owned())
            .collect();
        if !soon.is_empty() {
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            line.set_margin_top(12);
            let title = gtk::Label::builder()
                .label("Coming soon")
                .valign(gtk::Align::Start)
                .build();
            title.add_css_class("heading");
            let names = gtk::Label::builder()
                .label(crate::skills::join_names(&soon))
                .wrap(true)
                .xalign(0.0)
                .valign(gtk::Align::Start)
                .build();
            names.add_css_class("dim-label");
            line.append(&title);
            line.append(&names);
            group.add(&line);
        }
        self.page.add(&group);
        self.state.borrow_mut().groups = vec![group];
    }

    /// Draws the listing open over Integrations afresh: a kind's bots, each opening its page,
    /// or the owned hubs, each opening its web artifacts' settings.
    fn redraw_listing(&self) {
        let Some((listing, page, _)) = self.state.borrow().listing.clone() else {
            return;
        };
        for group in groups_of(&page) {
            page.remove(&group);
        }
        let group = adw::PreferencesGroup::new();
        match listing {
            Listing::Bots(kind) => {
                let (installed, asking, notes) = self.state.borrow().bots();
                let listed: Vec<&InstalledBot> =
                    installed.iter().filter(|bot| bot.kind == kind).collect();
                if !notes.is_empty() {
                    group.set_description(Some(&notes.join("\n")));
                }
                if listed.is_empty() {
                    let text = if asking {
                        "Asking your machines…"
                    } else {
                        "None yet"
                    };
                    group.add(&adw::ActionRow::builder().title(text).build());
                }
                for bot in listed {
                    group.add(&self.installed_row(bot));
                }
            }
            Listing::Hubs => {
                let hubs = self.state.borrow().web_hubs();
                if hubs.is_empty() {
                    group.add(&adw::ActionRow::builder().title("No hub of yours").build());
                }
                for hub in hubs {
                    let row = crate::design::status_row(
                        &hub.name,
                        &hub.state.label(),
                        hub.state.tone(),
                        None,
                        &[],
                        true,
                    );
                    let page = self.clone();
                    row.connect_activated(move |_| {
                        crate::web_artifacts::WebArtifactsPage::open(
                            &page, &page.nav, &hub.hub, &hub.name,
                        );
                    });
                    group.add(&row);
                }
            }
            Listing::JobHubs => {
                let hubs = self.state.borrow().jobs_hubs();
                if hubs.is_empty() {
                    group.add(&adw::ActionRow::builder().title("No hub").build());
                }
                for hub in hubs {
                    let row = crate::design::status_row(
                        &hub.name,
                        &hub.state.label(),
                        hub.state.tone(),
                        None,
                        &[],
                        true,
                    );
                    let page = self.clone();
                    row.connect_activated(move |_| page.open_jobs(&hub.hub));
                    group.add(&row);
                }
            }
            Listing::TrackerHubs(tracker) => {
                let hubs = self.state.borrow().tracker_hubs(tracker);
                group.set_description(Some("Pick the hub that finds and runs the tasks."));
                if hubs.is_empty() {
                    group.add(&adw::ActionRow::builder().title("No hub").build());
                }
                for hub in hubs {
                    let row = crate::design::status_row(
                        &hub.name,
                        &hub.state.label(),
                        hub.state.tone(),
                        None,
                        &[],
                        true,
                    );
                    let page = self.clone();
                    row.connect_activated(move |_| page.open_tracker_on(&hub.hub, tracker));
                    group.add(&row);
                }
            }
        }
        page.add(&group);
    }

    fn installed_row(&self, bot: &InstalledBot) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&bot.name))
            .subtitle(glib::markup_escape_text(&bot.detail()))
            .subtitle_lines(if bot.reason.is_some() { 0 } else { 1 })
            .activatable(bot.reason.is_none())
            .build();
        row.add_prefix(&logo(kind_logo(bot.kind), 34));
        if let Some(state) = bot.state {
            row.add_suffix(&crate::design::status(
                state_label(state),
                state_tone(state),
            ));
        }
        if bot.reason.is_none() {
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let page = self.clone();
            let (host_id, bot_id) = (bot.host_id.clone(), bot.bot_id.clone());
            row.connect_activated(move |_| page.open(&host_id, &bot_id));
        }
        row
    }

    /// Opens the bot's page: over its kind's bots when they are open, else over Integrations.
    pub fn open(&self, host_id: &HostId, bot_id: &BotId) {
        let page = adw::PreferencesPage::new();
        let view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let reload = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Reload")
            .build();
        let reloaded = self.clone();
        let asked = host_id.clone();
        reload.connect_clicked(move |_| reloaded.ask_bots(&asked));
        header.pack_end(&reload);
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        let bot = self.bot(host_id, bot_id);
        let name = bot
            .as_ref()
            .map_or_else(|| bot_id.to_string(), |bot| bot.name.clone());
        // Over its kind's bots when they are open, so back goes to them.
        let listing = match (&self.state.borrow().listing, &bot) {
            (Some((Listing::Bots(kind), _, shown)), Some(bot)) if *kind == bot.kind => {
                Some(shown.clone())
            }
            _ => None,
        };
        let over = listing.filter(|shown| {
            self.nav.visible_page().as_ref() == Some(shown) || self.nav.pop_to_page(shown)
        });
        if over.is_none() {
            self.pop_to_root();
        }
        self.nav.push(
            &adw::NavigationPage::builder()
                .title(&name)
                .tag("bot")
                .child(&view)
                .build(),
        );
        {
            let mut state = self.state.borrow_mut();
            state.open = Some((host_id.clone(), bot_id.clone(), page));
            state.error = None;
        }
        self.redraw_open();
        crate::bots::reload_memory(self, host_id, bot_id);
    }

    /// What the bot remembers, as last asked; `None` until asked.
    pub(crate) fn memory(&self, host_id: &HostId, bot_id: &BotId) -> crate::bots::Facts {
        self.state
            .borrow()
            .memory
            .get(&(host_id.clone(), bot_id.clone()))
            .cloned()
            .flatten()
    }

    pub(crate) fn set_memory(&self, host_id: &HostId, bot_id: &BotId, facts: crate::bots::Facts) {
        self.state
            .borrow_mut()
            .memory
            .insert((host_id.clone(), bot_id.clone()), facts);
        self.redraw_open();
    }

    /// The machine `host_id`'s name, or its id once it is gone.
    pub(crate) fn machine_name(&self, host_id: &HostId) -> String {
        self.state
            .borrow()
            .machines
            .iter()
            .find(|m| &m.host_id == host_id)
            .map_or_else(|| host_id.to_string(), |m| m.name.clone())
    }

    pub(crate) fn bot(&self, host_id: &HostId, bot_id: &BotId) -> Option<Bot> {
        self.state
            .borrow()
            .bots
            .get(host_id)?
            .list()
            .iter()
            .find(|bot| &bot.bot_id == bot_id)
            .cloned()
    }

    /// Draws the open bot's page afresh: what it shows changes with each change made there.
    fn redraw_open(&self) {
        let Some((host_id, bot_id, page)) = self.state.borrow().open.clone() else {
            return;
        };
        for group in groups_of(&page) {
            page.remove(&group);
        }
        let machine = self
            .state
            .borrow()
            .machines
            .iter()
            .find(|m| m.host_id == host_id)
            .cloned();
        let Some(machine) = machine else {
            return;
        };
        let Some(bot) = self.bot(&host_id, &bot_id) else {
            let gone = adw::PreferencesGroup::builder()
                .description("The machine no longer runs this bot.")
                .build();
            page.add(&gone);
            return;
        };
        let status = self
            .state
            .borrow()
            .bots
            .get(&host_id)
            .and_then(|b| b.statuses.get(&bot_id).cloned());
        for group in BotPage::groups(self, &machine, &bot, status.as_ref()) {
            page.add(&group);
        }
    }

    /// Applies `change` to the bot as the machine has it, then lists the bots again.
    pub(crate) fn change(&self, host_id: &HostId, bot_id: &BotId, change: impl FnOnce(&mut Bot)) {
        let Some(mut bot) = self.bot(host_id, bot_id) else {
            return;
        };
        change(&mut bot);
        self.put(host_id, bot);
    }

    fn put(&self, host_id: &HostId, bot: Bot) {
        // Shown at once; the machine's list replaces it.
        if let Some(entry) = self.state.borrow_mut().bots.get_mut(host_id)
            && let Some(Ok(list)) = entry.bots.as_mut()
            && let Some(at) = list.iter().position(|b| b.bot_id == bot.bot_id)
        {
            list[at] = bot.clone();
        }
        self.redraw_open();
        let Some(reply) = self.send(host_id, CommandBody::PutBot { bot: Box::new(bot) }) else {
            return;
        };
        let page = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            if let Err(err) = reply.await {
                page.state.borrow_mut().error = Some(err);
            } else {
                page.state.borrow_mut().error = None;
            }
            page.ask_bots(&host_id);
        });
    }

    fn remove(&self, host_id: &HostId, bot_id: &BotId) {
        let Some(reply) = self.send(
            host_id,
            CommandBody::RemoveBot {
                bot_id: bot_id.clone(),
            },
        ) else {
            return;
        };
        let page = self.clone();
        let host_id = host_id.clone();
        glib::spawn_future_local(async move {
            match reply.await {
                Ok(_) => page.pop_to_root(),
                Err(err) => {
                    let toast = page.state.borrow().toast.clone();
                    if let Some(toast) = toast {
                        toast(&err);
                    }
                }
            }
            page.ask_bots(&host_id);
        });
    }

    /// Adding a bot of `kind`: its machine, name and tokens. Saving puts the tokens into the
    /// machine's hub as machine-level secrets, in a set of the bot's own granted to the
    /// machine for its own use, then the bot on the machine. A device without a passkey has
    /// the hub ask your other devices to approve the secrets.
    // screen: add-bot
    pub fn add_bot(&self, anchor: &gtk::Button, kind: BotKind) {
        let machines = self.state.borrow().machines.clone();
        let targets: Vec<(HostId, String)> = bot_machines(&machines)
            .iter()
            .map(|m| (m.host_id.clone(), m.name.clone()))
            .collect();
        let names: Vec<&str> = targets.iter().map(|(_, name)| name.as_str()).collect();
        let machine = adw::ComboRow::builder()
            .title("Machine")
            .model(&gtk::StringList::new(&names))
            .build();
        let kinds = gtk::StringList::new(&["Slack", "Telegram"]);
        let chat = adw::ComboRow::builder()
            .title("Chat")
            .model(&kinds)
            .selected(u32::from(kind == BotKind::Telegram))
            .build();
        let name = adw::EntryRow::builder()
            .title("Name, as the chat shows it")
            .build();
        let token = adw::PasswordEntryRow::builder().title("Bot token").build();
        let app_token = adw::PasswordEntryRow::builder()
            .title("App-level token")
            .build();
        let fields = adw::PreferencesGroup::new();
        for row in [
            machine.upcast_ref::<gtk::Widget>(),
            chat.upcast_ref(),
            name.upcast_ref(),
            token.upcast_ref(),
            app_token.upcast_ref(),
        ] {
            fields.add(row);
        }
        let help = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .use_markup(true)
            .build();
        help.add_css_class("dim-label");
        let message = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .visible(false)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&fields);
        content.append(&help);
        content.append(&message);
        let slack_help = "Create a Slack app at <a href=\"https://api.slack.com/apps?new_app=1\">\
                          api.slack.com/apps</a> with Socket Mode, install it to your \
                          workspace, then paste its bot token (xoxb-) and an app-level token \
                          (xapp-).";
        let telegram_help = "Ask <a href=\"https://t.me/BotFather\">BotFather</a> for a new bot, \
                             then paste the token it gives.";
        let kind_of = |chat: &adw::ComboRow| {
            if chat.selected() == 1 {
                BotKind::Telegram
            } else {
                BotKind::Slack
            }
        };
        let sync = {
            let (help, app_token) = (help.clone(), app_token.clone());
            move |chat: &adw::ComboRow| {
                let slack = kind_of(chat) == BotKind::Slack;
                help.set_label(if slack { slack_help } else { telegram_help });
                app_token.set_visible(slack);
            }
        };
        sync(&chat);
        chat.connect_selected_notify(move |chat| sync(chat));
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Add a {} bot", kind_label(kind)))
            .body(
                "The tokens go to the machine’s hub as its secrets, never shown again. Your \
                 other devices may ask you to approve it.",
            )
            .extra_child(&content)
            .default_response("add")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("add", "Add bot")]);
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        let page = self.clone();
        dialog.connect_response(Some("add"), move |dialog, _| {
            dialog.set_can_close(false);
            let target = targets.get(machine.selected() as usize).cloned();
            let setup = BotSetup {
                kind: kind_of(&chat),
                name: name.text().trim().to_owned(),
                machine: target.clone().map(|(_, name)| name).unwrap_or_default(),
                token: token.text().trim().to_owned(),
                app_token: app_token.text().trim().to_owned(),
            };
            // The tokens leave the form before anything is sent.
            token.set_text("");
            app_token.set_text("");
            let (Some((host_id, _)), Ok(bot)) = (target, setup.bot()) else {
                let why = setup
                    .bot()
                    .err()
                    .unwrap_or_else(|| "Pick the machine that runs the bot.".to_owned());
                show(&message, &why, true);
                dialog.set_can_close(true);
                return;
            };
            show(&message, "Saving the tokens on the hub…", false);
            dialog.set_response_enabled("add", false);
            let page = page.clone();
            let dialog = dialog.clone();
            let message = message.clone();
            glib::spawn_future_local(async move {
                match page.save_bot(&host_id, bot, &setup).await {
                    Ok(()) => {
                        dialog.set_can_close(true);
                        dialog.force_close();
                        page.ask_bots(&host_id);
                    }
                    Err(err) => {
                        show(&message, &err, true);
                        dialog.set_can_close(true);
                        dialog.set_response_enabled("add", true);
                    }
                }
            });
        });
        dialog.present(Some(anchor));
    }

    /// Puts the bot's tokens on the hub that keeps `host_id`'s secrets, grants their set to
    /// it, then puts the bot on it.
    async fn save_bot(&self, host_id: &HostId, bot: Bot, setup: &BotSetup) -> Result<(), String> {
        let ask = |host: &HostId, command: CommandBody| {
            let reply = self.send(host, command);
            async move {
                match reply {
                    Some(reply) => reply.await,
                    None => Err("not connected".to_owned()),
                }
            }
        };
        let hub = self.secrets_hub(host_id, &ask(host_id, CommandBody::GetHubLink).await?)?;
        let CommandResult::Secrets { sets, .. } = ask(&hub, CommandBody::ListSecrets).await? else {
            return Err("the hub did not list its secrets".to_owned());
        };
        let set = setup.secret_set();
        if !sets.iter().any(|s| s.name == set) {
            ask(
                &hub,
                CommandBody::CreateSecretSet {
                    set: set.clone(),
                    assertion: None,
                },
            )
            .await?;
        }
        for (secret, value, what) in setup.tokens() {
            let value = SecretValue::new(value).ok_or("A token is empty or too long.")?;
            ask(
                &hub,
                CommandBody::PutSecret {
                    set: set.clone(),
                    name: secret.to_owned(),
                    description: format!(
                        "{} {what} token of the bot {}",
                        kind_label(setup.kind),
                        bot.name
                    ),
                    value,
                    assertion: None,
                },
            )
            .await?;
        }
        ask(
            &hub,
            CommandBody::GrantSecretSet {
                set,
                host_id: host_id.clone(),
                host_use: true,
                assertion: None,
            },
        )
        .await?;
        ask(host_id, CommandBody::PutBot { bot: Box::new(bot) }).await?;
        Ok(())
    }

    /// The paired hub that keeps `host_id`'s secrets, which this device owns.
    fn secrets_hub(&self, host_id: &HostId, link: &CommandResult) -> Result<HostId, String> {
        let CommandResult::HubLink { is_hub, hub, .. } = link else {
            return Err("the machine did not say where it backs up".to_owned());
        };
        if *is_hub {
            return Err("A hub runs no bots.".to_owned());
        }
        let Some(hub) = hub else {
            return Err(
                "The machine is linked to no hub, which keeps the bot’s tokens. Link it to one \
                 from the herder app on your Mac or iPhone."
                    .to_owned(),
            );
        };
        if !hub.secrets {
            return Err(
                "The machine fetches no secrets from its hub. Turn on Secrets for it \
                        from the herder app on your Mac or iPhone."
                    .to_owned(),
            );
        }
        let state = self.state.borrow();
        state
            .machines
            .iter()
            .find(|m| {
                m.fingerprint.eq_ignore_ascii_case(&hub.fingerprint)
                    && m.role == Some(Role::Owner)
                    && &m.host_id != host_id
            })
            .map(|m| m.host_id.clone())
            .ok_or_else(|| "Pair this device with the machine’s hub as its owner.".to_owned())
    }
}

/// A bot being added, from the Add Bot form.
struct BotSetup {
    kind: BotKind,
    name: String,
    /// The machine's name, the bot's when it has none.
    machine: String,
    token: String,
    app_token: String,
}

impl BotSetup {
    const BOT_TOKEN: &str = "BOT_TOKEN";
    const APP_TOKEN: &str = "APP_TOKEN";

    fn bot_name(&self) -> &str {
        if self.name.is_empty() {
            &self.machine
        } else {
            &self.name
        }
    }

    /// The bot's id, from its name: lowercase letters, digits and single hyphens.
    fn bot_id(&self) -> String {
        let lower = self.bot_name().to_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
            .filter(|word| !word.is_empty())
            .collect();
        words.join("-").chars().take(48).collect()
    }

    fn secret_set(&self) -> String {
        format!("bot-{}", self.bot_id())
    }

    fn tokens(&self) -> Vec<(&'static str, String, &'static str)> {
        let mut tokens = vec![(Self::BOT_TOKEN, self.token.clone(), "bot")];
        if self.kind == BotKind::Slack {
            tokens.push((Self::APP_TOKEN, self.app_token.clone(), "app-level"));
        }
        tokens
    }

    /// The bot to put, or what is wrong with the form.
    fn bot(&self) -> Result<Bot, String> {
        if self.bot_id().is_empty() {
            return Err("Name the bot, as the chat shows it, such as trash-can.".to_owned());
        }
        if self.kind == BotKind::Slack {
            if !self.token.starts_with("xoxb-") {
                return Err("The bot token starts with xoxb-.".to_owned());
            }
            if !self.app_token.starts_with("xapp-") {
                return Err("The app-level token starts with xapp-.".to_owned());
            }
        } else if self.token.is_empty() {
            return Err("Enter the bot’s token.".to_owned());
        }
        let set = self.secret_set();
        Ok(Bot {
            bot_id: BotId::new(self.bot_id()),
            kind: self.kind,
            name: self.bot_name().to_owned(),
            token: SecretRef {
                set: Some(set.clone()),
                name: Self::BOT_TOKEN.to_owned(),
            },
            app_token: (self.kind == BotKind::Slack).then(|| SecretRef {
                set: Some(set.clone()),
                name: Self::APP_TOKEN.to_owned(),
            }),
            allow: Vec::new(),
            defaults: BotDefaults::default(),
            channel_bindings: Vec::new(),
            instructions: None,
        })
    }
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

/// What a person may do with a bot, as a preset of [`BotUser`]'s five switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotRole {
    Driver,
    Owner,
    Approver,
    Watcher,
    Custom,
}

impl BotRole {
    const PRESETS: [BotRole; 4] = [Self::Driver, Self::Owner, Self::Approver, Self::Watcher];

    /// The preset's switches: DM, channels, approve, notify, owner.
    fn switches(self) -> Option<(bool, bool, bool, bool, bool)> {
        match self {
            Self::Driver => Some((true, true, false, false, false)),
            Self::Owner => Some((true, true, true, false, true)),
            Self::Approver => Some((true, true, true, false, false)),
            Self::Watcher => Some((false, false, false, true, false)),
            Self::Custom => None,
        }
    }

    pub fn of(user: &BotUser) -> Self {
        let switches = (
            user.dm,
            user.channels,
            user.approve,
            user.notify,
            user.owner,
        );
        Self::PRESETS
            .into_iter()
            .find(|role| role.switches() == Some(switches))
            .unwrap_or(Self::Custom)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Driver => "Driver",
            Self::Owner => "Owner",
            Self::Approver => "Approver",
            Self::Watcher => "Watcher",
            Self::Custom => "Custom",
        }
    }

    fn apply(self, user: &mut BotUser) {
        if let Some((dm, channels, approve, notify, owner)) = self.switches() {
            user.dm = dm;
            user.channels = channels;
            user.approve = approve;
            user.notify = notify;
            user.owner = owner;
        }
    }
}

const LEGEND: &str = "Driver: starts sessions in DMs and channels. Approver: a driver who may \
                      also press Allow. Owner: an approver who also manages the bot from chat, \
                      binding channels and changing its memory. Watcher: only gets notified. \
                      Custom: any mix of a person's switches.";

/// Removing `bot` from `machine`, stated in full: what goes with it from the machine's config.
/// Its tokens stay in the hub and its sessions on the machine.
/// What removing a bot loses for good.
const BOT_REMOVAL_LOSS: &str = "herder deletes its settings. To bring it back, add the bot again and set up its people and channels anew.";

pub(crate) fn bot_removal(bot: &Bot, machine: &str) -> crate::design::DestructiveAction {
    let channels = bot.channel_bindings.len();
    let mut settings = Vec::new();
    if !bot.allow.is_empty() {
        settings.push(format!("its {}", people_count(bot.allow.len())));
    }
    match channels {
        0 => {}
        1 => settings.push("1 channel".to_owned()),
        n => settings.push(format!("{n} channels")),
    }
    if bot.instructions.is_some() {
        settings.push("its instructions".to_owned());
    }
    settings.push("its defaults for new threads".to_owned());
    let settings = match settings.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, [first])) => format!("{first} and {last}"),
        Some((last, rest)) => format!("{}, and {last}", rest.join(", ")),
        None => String::new(),
    };
    let kind = kind_label(bot.kind);
    crate::design::DestructiveAction {
        verb: "Remove".to_owned(),
        object: format!("{kind} bot"),
        identity: bot.name.clone(),
        detail: String::new(),
        scope: crate::design::Scope::Machine(machine.to_owned()),
        preposition: "from".to_owned(),
        consequences: vec![
            format!("It stops answering in {kind} now."),
            format!("Its settings: {settings}."),
        ],
        recovery: None,
        irreversible: Some(BOT_REMOVAL_LOSS.to_owned()),
    }
}

/// What a person may do, in a few words: "DMs, channels, approves".
fn abilities(user: &BotUser) -> String {
    let parts: Vec<&str> = [
        (user.dm, "DMs"),
        (user.channels, "channels"),
        (user.approve, "approves"),
        (user.notify, "notified"),
        (user.owner, "manages"),
    ]
    .into_iter()
    .filter_map(|(on, what)| on.then_some(what))
    .collect();
    match parts.as_slice() {
        [] => "Nothing yet".to_owned(),
        ["DMs"] => "DMs only".to_owned(),
        _ => {
            let line = parts.join(", ");
            let mut chars = line.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// The title of what a bot on a machine linked to a hub does.
const PERSONAL_AGENTS_TITLE: &str = "Each person talks to their own personal agent";

/// How a bot on a machine linked to `hub` works.
fn personal_agents(hub: &str) -> String {
    format!(
        "Linked to {hub}. A direct message or a mention goes to the sender’s personal agent, \
         which answers in the thread. Reply there to answer its questions; Stop stops it. Link \
         each person above to their herder user: anyone not linked reaches no agent."
    )
}

/// A bot's page, in the settings pattern: what needs fixing, a row per person with their
/// role, what new threads run on, about it, then removing it. On a machine linked to a hub,
/// where every message goes to its sender's personal agent, it says so instead of what new
/// threads run on, which the bot then starts none of. Each change applies as made.
// screen: bot-page
struct BotPage;

impl BotPage {
    fn groups(
        integrations: &IntegrationsPage,
        machine: &Machine,
        bot: &Bot,
        status: Option<&BotStatus>,
    ) -> Vec<adw::PreferencesGroup> {
        let mut groups = Vec::new();
        let host_id = machine.host_id.clone();
        let bot_id = bot.bot_id.clone();

        let top = adw::PreferencesGroup::new();
        let summary = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&bot.name))
            .subtitle(glib::markup_escape_text(&format!(
                "{} bot on {} · {}",
                kind_label(bot.kind),
                machine.name,
                people_count(bot.allow.len())
            )))
            .build();
        summary.add_prefix(&logo(kind_logo(bot.kind), 36));
        if let Some(status) = status {
            let state = gtk::Label::new(Some(state_label(status.state)));
            state.add_css_class("dim-label");
            summary.add_suffix(&state);
        }
        top.add(&summary);
        // The summary says the state; the row says what to do, and why.
        if let Some(status) = status
            && let (Some(action), Some(fix)) = (state_action(status.state), state_fix(status.state))
        {
            let attention = adw::ActionRow::builder()
                .title(action)
                .subtitle(fix)
                .subtitle_lines(0)
                .build();
            // Only the glyph carries the colour; the row stays neutral.
            let glyph = gtk::Image::from_icon_name("dialog-warning-symbolic");
            glyph.add_css_class("warning");
            attention.add_prefix(&glyph);
            top.add(&attention);
        }
        if let Some(error) = integrations.state.borrow().error.clone() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&error))
                .title_lines(0)
                .build();
            row.add_css_class("error");
            top.add(&row);
        }
        groups.push(top);

        // People.
        let add = crate::design::button("Add…", crate::design::Kind::Secondary);
        add.set_tooltip_text(Some("Add person"));
        let page = integrations.clone();
        let (host, id) = (host_id.clone(), bot_id.clone());
        add.connect_clicked(move |button| page.add_person(button, &host, &id));
        let people = crate::design::group("People", Some(&add));
        if bot.allow.is_empty() {
            let row = adw::ActionRow::builder()
                .title("No one yet. The bot answers only the people listed here.")
                .title_lines(0)
                .build();
            row.add_css_class("dim-label");
            people.add(&row);
        } else if !bot.allow.iter().any(|user| user.owner) {
            let row = adw::ActionRow::builder()
                .title("No owner")
                .subtitle(
                    "Anyone driving the bot can rebind its channels and change its memory. Make \
                     someone an owner.",
                )
                .subtitle_lines(0)
                .build();
            // Only the glyph carries the colour; the row stays neutral.
            let glyph = gtk::Image::from_icon_name("dialog-warning-symbolic");
            glyph.add_css_class("warning");
            row.add_prefix(&glyph);
            people.add(&row);
        }
        for user in &bot.allow {
            let role = BotRole::of(user);
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&user.display_name))
                .subtitle(if role == BotRole::Custom {
                    abilities(user)
                } else {
                    String::new()
                })
                .activatable(true)
                .build();
            let page = integrations.clone();
            let (host, id, person) = (
                host_id.clone(),
                bot_id.clone(),
                user.external_user_id.clone(),
            );
            row.connect_activated(move |row| {
                if let Some(sheet) = crate::bots::person_sheet(&page, &host, &id, &person) {
                    sheet.present(Some(row));
                }
            });
            let mut labels: Vec<&str> = BotRole::PRESETS.iter().map(|r| r.label()).collect();
            if role == BotRole::Custom {
                labels.push(BotRole::Custom.label());
            }
            let pick = gtk::DropDown::from_strings(&labels);
            pick.set_valign(gtk::Align::Center);
            pick.set_tooltip_text(Some(&format!("Role of {}\n\n{LEGEND}", user.display_name)));
            pick.set_selected(
                BotRole::PRESETS
                    .iter()
                    .position(|r| *r == role)
                    .unwrap_or(BotRole::PRESETS.len()) as u32,
            );
            let page = integrations.clone();
            let (host, id, person) = (
                host_id.clone(),
                bot_id.clone(),
                user.external_user_id.clone(),
            );
            pick.connect_selected_notify(move |pick| {
                let Some(role) = BotRole::PRESETS.get(pick.selected() as usize).copied() else {
                    return;
                };
                if role == BotRole::of_id(&page, &host, &id, &person) {
                    return;
                }
                page.change(&host, &id, |bot| {
                    if let Some(user) = bot.allow.iter_mut().find(|u| u.external_user_id == person)
                    {
                        role.apply(user);
                    }
                });
            });
            row.add_suffix(&pick);
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            people.add(&row);
        }
        groups.push(people);

        let knowledge = adw::PreferencesGroup::builder()
            .title("Instructions &amp; memory")
            .build();
        let rows = [
            (
                "Instructions",
                crate::bots::instructions_summary(bot.instructions.as_deref()),
            ),
            (
                "Memory",
                crate::bots::memory_summary(&integrations.memory(&host_id, &bot_id)),
            ),
        ];
        for (title, value) in rows {
            let row = adw::ActionRow::builder()
                .title(title)
                .activatable(true)
                .build();
            let value = gtk::Label::builder()
                .label(&value)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(36)
                .build();
            value.add_css_class("dim-label");
            row.add_suffix(&value);
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let page = integrations.clone();
            let (host, id) = (host_id.clone(), bot_id.clone());
            row.connect_activated(move |row| {
                if let Some(sheet) = crate::bots::KnowledgeSheet::open(&page, &host, &id) {
                    sheet.present(Some(row));
                }
            });
            knowledge.add(&row);
        }
        groups.push(knowledge);

        match integrations.hub_of(&host_id) {
            Some(hub) => groups.push(Self::personal_agents(&hub)),
            None => groups.push(Self::new_threads(integrations, machine, bot)),
        }

        // About.
        let about = adw::PreferencesGroup::builder().title("About").build();
        let mut facts = vec![
            ("Bot id", bot.bot_id.to_string()),
            ("Machine", machine.name.clone()),
            ("Bot token", bot.token.to_string()),
        ];
        if let Some(app) = &bot.app_token {
            facts.push(("App token", app.to_string()));
        }
        if let Some(error) = status.and_then(|status| status.last_error.as_ref()) {
            facts.push(("Last error", error.message.clone()));
        }
        for (label, value) in facts {
            let row = adw::ActionRow::builder()
                .title(label)
                .subtitle(glib::markup_escape_text(&value))
                .subtitle_selectable(true)
                .subtitle_lines(0)
                .build();
            row.add_css_class("property");
            about.add(&row);
        }
        groups.push(about);

        let danger = adw::PreferencesGroup::new();
        let remove = adw::ActionRow::builder()
            .title("Remove bot")
            .subtitle(format!("The {} app stays installed", kind_label(bot.kind)))
            .build();
        let button = crate::design::button("Remove…", crate::design::Kind::Danger);
        let page = integrations.clone();
        let (host, id) = (host_id.clone(), bot_id.clone());
        let (removed, machine_name) = (bot.clone(), machine.name.clone());
        button.connect_clicked(move |button| {
            let page = page.clone();
            let (host, id) = (host.clone(), id.clone());
            crate::design::confirm_destructive(
                button,
                &bot_removal(&removed, &machine_name),
                move || page.remove(&host, &id),
            );
        });
        remove.add_suffix(&button);
        danger.add(&remove);
        groups.push(danger);
        groups
    }

    /// What a bot on a machine linked to `hub` does: each sender talks to their own personal
    /// agent, in the chat.
    fn personal_agents(hub: &str) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("Messages").build();
        let row = adw::ActionRow::builder()
            .title(PERSONAL_AGENTS_TITLE)
            .subtitle(glib::markup_escape_text(&personal_agents(hub)))
            .subtitle_lines(0)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
        group.add(&row);
        group
    }

    /// What a new thread runs on: its project, provider, model and permissions, each "as new
    /// sessions pick" when unset.
    fn new_threads(
        integrations: &IntegrationsPage,
        machine: &Machine,
        bot: &Bot,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("New threads")
            .build();
        let defaults = bot.defaults.clone();
        let host_id = machine.host_id.clone();
        let bot_id = bot.bot_id.clone();

        let combo = |title: &str, subtitle: Option<&str>, labels: &[String], at: usize| {
            let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
            let row = adw::ComboRow::builder()
                .title(title)
                .model(&gtk::StringList::new(&labels))
                .selected(at as u32)
                .build();
            if let Some(subtitle) = subtitle {
                row.set_subtitle(subtitle);
            }
            row
        };

        // Project.
        let projects: Vec<_> = machine.projects.clone();
        let mut labels = vec!["None, a chat".to_owned()];
        labels.extend(projects.iter().map(|p| p.name.clone()));
        let at = defaults
            .project_id
            .as_ref()
            .and_then(|id| projects.iter().position(|p| &p.project_id == id))
            .map_or(0, |at| at + 1);
        let project = combo(
            "Project",
            Some("When the channel has none of its own"),
            &labels,
            at,
        );
        let page = integrations.clone();
        let (host, id) = (host_id.clone(), bot_id.clone());
        project.connect_selected_notify(move |row| {
            let picked = (row.selected() as usize)
                .checked_sub(1)
                .and_then(|at| projects.get(at))
                .map(|p| p.project_id.clone());
            page.change(&host, &id, |bot| bot.defaults.project_id = picked);
        });
        group.add(&project);

        // Provider.
        let mut providers: Vec<Provider> = Vec::new();
        for account in &machine.accounts {
            if !providers.contains(&account.provider) {
                providers.push(account.provider.clone());
            }
        }
        if let Some(provider) = &defaults.provider
            && !providers.contains(provider)
        {
            providers.push(provider.clone());
        }
        let mut labels = vec!["Default".to_owned()];
        labels.extend(providers.iter().map(provider_name));
        let at = defaults
            .provider
            .as_ref()
            .and_then(|p| providers.iter().position(|q| q == p))
            .map_or(0, |at| at + 1);
        let provider = combo("Provider", None, &labels, at);
        let page = integrations.clone();
        let (host, id) = (host_id.clone(), bot_id.clone());
        let picks = providers.clone();
        provider.connect_selected_notify(move |row| {
            let picked = (row.selected() as usize)
                .checked_sub(1)
                .and_then(|at| picks.get(at))
                .cloned();
            page.change(&host, &id, |bot| {
                bot.defaults.provider = picked;
                bot.defaults.account_ids.clear();
                bot.defaults.model = None;
            });
        });
        group.add(&provider);

        // Model, of the provider's catalog.
        let models = model_choices(defaults.provider.as_ref(), defaults.model.as_deref());
        let mut labels = vec!["Provider’s default".to_owned()];
        labels.extend(models.iter().map(|(_, name)| name.clone()));
        let at = defaults
            .model
            .as_ref()
            .and_then(|m| models.iter().position(|(id, _)| id == m))
            .map_or(0, |at| at + 1);
        let model = combo("Model", None, &labels, at);
        model.set_sensitive(defaults.provider.is_some());
        let page = integrations.clone();
        let (host, id) = (host_id.clone(), bot_id.clone());
        model.connect_selected_notify(move |row| {
            let picked = (row.selected() as usize)
                .checked_sub(1)
                .and_then(|at| models.get(at))
                .map(|(id, _)| id.clone());
            page.change(&host, &id, |bot| bot.defaults.model = picked);
        });
        group.add(&model);

        // Permissions.
        const MODES: [PermissionMode; 4] = [
            PermissionMode::ReadOnly,
            PermissionMode::Ask,
            PermissionMode::AutoEdit,
            PermissionMode::FullAccess,
        ];
        let mut labels = vec!["Default".to_owned()];
        labels.extend(MODES.iter().map(|m| mode_label(*m).to_owned()));
        let at = defaults
            .permission_mode
            .and_then(|m| MODES.iter().position(|n| *n == m))
            .map_or(0, |at| at + 1);
        let mode = combo(
            "Permissions",
            Some("What agents may do without asking"),
            &labels,
            at,
        );
        let page = integrations.clone();
        let (host, id) = (host_id, bot_id);
        mode.connect_selected_notify(move |row| {
            let picked = (row.selected() as usize)
                .checked_sub(1)
                .and_then(|at| MODES.get(at))
                .copied();
            page.change(&host, &id, |bot| bot.defaults.permission_mode = picked);
        });
        group.add(&mode);
        group
    }
}

impl BotRole {
    /// The role of `person` on the bot as the page has it now.
    fn of_id(page: &IntegrationsPage, host_id: &HostId, bot_id: &BotId, person: &str) -> Self {
        page.bot(host_id, bot_id)
            .and_then(|bot| {
                bot.allow
                    .iter()
                    .find(|u| u.external_user_id == person)
                    .map(Self::of)
            })
            .unwrap_or(Self::Custom)
    }
}

impl IntegrationsPage {
    /// Adds a person to the bot: their member ID, which the chat does not list for the bot,
    /// and name. They start as an approver, and an owner when they are the bot's first.
    fn add_person(&self, anchor: &impl IsA<gtk::Widget>, host_id: &HostId, bot_id: &BotId) {
        let member = adw::EntryRow::builder().title("Member ID").build();
        member.add_css_class("monospace");
        let name = adw::EntryRow::builder()
            .title("Name")
            .activates_default(true)
            .build();
        let rows = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        rows.add_css_class("boxed-list");
        rows.append(&member);
        rows.append(&name);
        let message = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .visible(false)
            .build();
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 6);
        fields.append(&rows);
        fields.append(&message);
        let dialog = adw::AlertDialog::builder()
            .heading("Add person")
            .body("In Slack, open their profile, then ⋯ › Copy member ID.")
            .extra_child(&fields)
            .default_response("add")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("add", "Add")]);
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        let page = self.clone();
        let (host, id) = (host_id.clone(), bot_id.clone());
        dialog.connect_response(Some("add"), move |dialog, _| {
            let people = page
                .bot(&host, &id)
                .map(|bot| bot.allow)
                .unwrap_or_default();
            match person(&member.text(), &name.text(), &people) {
                Ok(user) => page.change(&host, &id, |bot| bot.allow.push(user)),
                Err(why) => {
                    dialog.set_can_close(false);
                    show(&message, &why, true);
                    let dialog = dialog.clone();
                    glib::idle_add_local_once(move || dialog.set_can_close(true));
                }
            }
        });
        dialog.present(Some(anchor));
    }
}

/// The person a member ID and name make: every switch but Notify on, and Owner too when they
/// are the bot's first.
fn person(member: &str, name: &str, people: &[BotUser]) -> Result<BotUser, String> {
    let id = member.trim().to_uppercase();
    let name = name.trim();
    if id.is_empty() || name.is_empty() {
        return Err("Give their member ID and name.".to_owned());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return Err(
            "A member ID is letters and digits, such as U012AB3CD: Slack shows it in their \
             profile, under ⋯ › Copy member ID."
                .to_owned(),
        );
    }
    if people.iter().any(|u| u.external_user_id == id) {
        return Err(format!("{id} is on the list already."));
    }
    Ok(BotUser {
        external_user_id: id,
        display_name: name.to_owned(),
        dm: true,
        channels: true,
        approve: true,
        notify: false,
        owner: people.is_empty(),
        user_id: None,
    })
}

fn provider_name(provider: &Provider) -> String {
    herder_client_core::catalog_entry(provider).map_or_else(
        || provider.as_str().to_owned(),
        |e| e.display_name.to_owned(),
    )
}

/// The models a bot's Model menu offers, as (id, name): the provider's catalog, then the bot's
/// own model when the catalog no longer lists it.
fn model_choices(provider: Option<&Provider>, model: Option<&str>) -> Vec<(String, String)> {
    let mut models: Vec<(String, String)> = provider
        .and_then(herder_client_core::catalog_entry)
        .map(|entry| {
            entry
                .models
                .iter()
                .map(|m| (m.id.to_owned(), m.name.to_owned()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(model) = model
        && !models.iter().any(|(id, _)| id == model)
    {
        models.push((model.to_owned(), model_name(provider, model)));
    }
    models
}

/// A model's name: the catalog's, else a Claude model's name read from its id
/// ("claude-opus-4-5" is "Claude Opus 4.5"), else its id.
fn model_name(provider: Option<&Provider>, id: &str) -> String {
    provider
        .and_then(herder_client_core::catalog_entry)
        .and_then(|entry| entry.models.iter().find(|m| m.id == id))
        .map(|m| m.name.to_owned())
        .or_else(|| claude_name(id))
        .unwrap_or_else(|| id.to_owned())
}

/// "claude-<family>-<major>[-<minor>][-<date>]" as people write it; `None` for any other id.
fn claude_name(id: &str) -> Option<String> {
    let mut parts: Vec<&str> = id.split('-').collect();
    let family = match parts.get(1).copied() {
        Some("opus") => "Opus",
        Some("sonnet") => "Sonnet",
        Some("haiku") => "Haiku",
        Some("fable") => "Fable",
        _ => return None,
    };
    if parts.len() < 3 || parts[0] != "claude" {
        return None;
    }
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if parts.len() > 3
        && parts
            .last()
            .is_some_and(|last| last.len() == 8 && numeric(last))
    {
        parts.pop();
    }
    let version = &parts[2..];
    if !(1..=2).contains(&version.len()) || !version.iter().all(|part| numeric(part)) {
        return None;
    }
    Some(format!("Claude {family} {}", version.join(".")))
}

pub fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "Read only",
        PermissionMode::Ask => "Ask",
        PermissionMode::AutoEdit => "Auto edit",
        PermissionMode::FullAccess => "Full access",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(id: &str, kind: BotKind, state: Option<BotState>, reason: Option<&str>) -> InstalledBot {
        InstalledBot {
            host_id: HostId::new("devbox"),
            bot_id: BotId::new(id),
            kind,
            name: id.to_owned(),
            machine: "devbox".to_owned(),
            state,
            people: Some(1),
            reason: reason.map(str::to_owned),
        }
    }

    /// The Model menu names a bot's model, even one the catalog no longer lists.
    #[test]
    fn a_bots_model_reads_as_its_name_even_once_dropped() {
        let claude = Provider::Claude;
        let names = |model: &str| {
            model_choices(Some(&claude), Some(model))
                .into_iter()
                .find(|(id, _)| id == model)
                .map(|(_, name)| name)
        };
        assert_eq!(names("claude-opus-5-6").as_deref(), Some("Claude Opus 5.6"));
        assert_eq!(names("claude-opus-5-5").as_deref(), Some("Claude Opus 5.5"));
        assert_eq!(
            names("claude-sonnet-4-20250514").as_deref(),
            Some("Claude Sonnet 4")
        );
        // An id that is no Claude model stays as it is.
        assert_eq!(names("my-model").as_deref(), Some("my-model"));
        assert_eq!(model_name(None, "claude-opus-5-5"), "Claude Opus 5.5");
    }

    /// Several bots of a kind are one row, whose line counts them and says how they stand.
    #[test]
    fn a_kinds_bots_are_one_row_that_says_how_they_stand() {
        let slack = BotKind::Slack;
        let one = [bot("draugelis", slack, Some(BotState::Connected), None)];
        assert_eq!(
            Summary::bots(&one, slack, false, false),
            Summary::toned("1 workspace · Connected", Tone::Success)
        );
        // None of the kind: Set up, once every machine has answered.
        assert_eq!(
            Summary::bots(&one, BotKind::Telegram, false, false),
            Summary::not_set_up()
        );
        assert_eq!(Summary::bots(&[], slack, true, false), Summary::plain(""));
        assert_eq!(
            Summary::bots(&[], slack, false, true).text,
            "Couldn’t list the bots"
        );
        let two = [
            bot("draugelis", slack, Some(BotState::Connected), None),
            bot("acme-ops", slack, Some(BotState::TokenRejected), None),
        ];
        assert_eq!(
            Summary::bots(&two, slack, false, false),
            Summary::toned("2 workspaces · 1 needs attention", Tone::Warning)
        );
        let telegram = BotKind::Telegram;
        let three = [
            bot("a", telegram, Some(BotState::Connected), None),
            bot("b", telegram, Some(BotState::WaitingForHub), None),
            bot("c", telegram, Some(BotState::Unsupported), None),
        ];
        assert_eq!(
            Summary::bots(&three, telegram, false, false).text,
            "3 bots · 2 need attention"
        );
        // One this device can't manage, or whose state is not known yet, is only counted.
        let mixed = [
            bot("a", slack, Some(BotState::Connected), None),
            bot("b", slack, None, Some("devbox is offline.")),
        ];
        assert_eq!(
            Summary::bots(&mixed, slack, false, false),
            Summary::plain("2 workspaces")
        );
    }

    /// Web artifacts are one row whatever number of hubs: on for one, it names where; on for
    /// several, it counts them.
    #[test]
    fn web_artifacts_are_one_row_whatever_number_of_hubs() {
        let on = |host: &str| HubWeb::On(Some(host.to_owned()));
        assert_eq!(
            Summary::web(&[on("herder.minvs.one"), HubWeb::Unreachable]),
            Summary::toned("On · herder.minvs.one", Tone::Success)
        );
        assert_eq!(
            Summary::web(&[on("a.example.com"), HubWeb::On(None), HubWeb::Off]),
            Summary::toned("On for 2 hubs", Tone::Success)
        );
        assert_eq!(
            Summary::web(&[HubWeb::Off, HubWeb::Unreachable]),
            Summary::not_set_up()
        );
        assert_eq!(
            Summary::web(&[HubWeb::Unreachable]),
            Summary::toned("Can’t reach", Tone::Neutral)
        );
        assert_eq!(
            Summary::web(&[HubWeb::Off, HubWeb::Asking]),
            Summary::plain("")
        );
        assert_eq!(Summary::web(&[]), Summary::plain("Needs a hub"));
        assert_eq!(url_host("https://herder.minvs.one/a/x"), "herder.minvs.one");
        assert_eq!(url_host("herder.minvs.one"), "herder.minvs.one");
    }

    /// A hub this device is not connected to can't be reached, whatever was last read of it;
    /// one whose herder is too old says so, to be left out.
    /// Scheduled jobs is one row whatever number of hubs: on for one, it says so; off
    /// everywhere, it offers Set up; with no hub, it needs one.
    #[test]
    fn scheduled_jobs_is_one_row_whatever_number_of_hubs() {
        assert_eq!(Summary::jobs(&[]).text, "Needs a hub");
        assert_eq!(
            Summary::jobs(&[HubJobs::On, HubJobs::Off]),
            Summary::toned("On", Tone::Success)
        );
        assert_eq!(
            Summary::jobs(&[HubJobs::On, HubJobs::On]).text,
            "On for 2 hubs"
        );
        let off = Summary::jobs(&[HubJobs::Off, HubJobs::Unreachable]);
        assert_eq!((off.text.as_str(), off.set_up), ("Off", true));
        assert_eq!(Summary::jobs(&[HubJobs::Unreachable]).text, "Can’t reach");
    }

    #[test]
    fn a_hubs_web_artifacts_stand_by_its_connection_first() {
        let mut hub = crate::lists::tests::machine("h-hub", "home-hub", Vec::new());
        let web = WebArtifacts {
            settings: herder_protocol::WebArtifactSettings {
                enabled: true,
                listen: None,
                public_url: Some("https://artifacts.example.com".to_owned()),
                retention_days: None,
                storage: herder_protocol::WebArtifactStorage::Disk,
            },
            deployment: false,
            storage_keys: true,
        };
        assert_eq!(
            HubWeb::of(&hub, Some(&Ok(web.clone()))),
            HubWeb::On(Some("artifacts.example.com".to_owned()))
        );
        assert_eq!(HubWeb::of(&hub, None), HubWeb::Asking);
        assert_eq!(
            HubWeb::of(&hub, Some(&Err(crate::app::NEWER_HERDER.to_owned()))),
            HubWeb::TooOld
        );
        hub.connection = ConnectionState::Disconnected {
            error: "timed out".to_owned(),
        };
        assert_eq!(HubWeb::of(&hub, Some(&Ok(web))), HubWeb::Unreachable);
    }

    #[test]
    fn a_bots_id_comes_from_its_name_and_its_tokens_are_checked() {
        let mut setup = BotSetup {
            kind: BotKind::Slack,
            name: "Trash Can!".to_owned(),
            machine: "studio".to_owned(),
            token: "xoxb-1".to_owned(),
            app_token: "nope".to_owned(),
        };
        assert_eq!(setup.bot_id(), "trash-can");
        assert_eq!(
            setup.bot().err().as_deref(),
            Some("The app-level token starts with xapp-.")
        );
        setup.app_token = "xapp-1".to_owned();
        let bot = setup.bot().expect("a bot");
        assert_eq!(bot.token.to_string(), "bot-trash-can/BOT_TOKEN");
        assert_eq!(
            bot.app_token.map(|t| t.to_string()).as_deref(),
            Some("bot-trash-can/APP_TOKEN")
        );
        setup.name.clear();
        assert_eq!(setup.bot_id(), "studio");
    }

    #[test]
    fn removing_a_bot_says_its_settings_are_lost_for_good() {
        let setup = BotSetup {
            kind: BotKind::Slack,
            name: "trash-can".to_owned(),
            machine: "studio".to_owned(),
            token: "xoxb-1".to_owned(),
            app_token: "xapp-1".to_owned(),
        };
        let mut bot = setup.bot().expect("a bot");
        bot.bot_id = BotId::new("bot-01");
        bot.channel_bindings.push(herder_protocol::ChannelBinding {
            channel_id: "C04WEB0001".to_owned(),
            project_id: herder_protocol::ProjectId::new("web"),
        });
        let removal = bot_removal(&bot, "studio");
        assert_eq!(removal.title(), "Remove this Slack bot?");
        assert_eq!(removal.irreversible_message(), BOT_REMOVAL_LOSS);
        // Its id is internal: the dialog names it by name alone.
        assert_eq!(removal.detail, "");
        assert_eq!(
            removal.consequences[1],
            "Its settings: 1 channel and its defaults for new threads."
        );
    }

    #[test]
    fn a_persons_switches_read_as_a_role() {
        let mut user = person("u012", "Sam", &[]).expect("a person");
        assert_eq!(BotRole::of(&user), BotRole::Owner);
        BotRole::Watcher.apply(&mut user);
        assert_eq!(BotRole::of(&user), BotRole::Watcher);
        user.dm = true;
        assert_eq!(BotRole::of(&user), BotRole::Custom);
        assert_eq!(abilities(&user), "DMs, notified");
        assert!(person("U012", "Kim", std::slice::from_ref(&user)).is_err());
    }
}
