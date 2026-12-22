//! The Hub as the web app words it: each hub with the machines that sync to it and the ones of
//! yours this browser is not signed in to, then the machines that sync to none; what needs you
//! and the updates that are out; your devices; and a hub's page, its hosts, secrets and
//! provider logins. Unit tests cover the words; the pages are `hub_view` and `hub_page_view`.

use std::collections::BTreeMap;

use herder_client_core::{ConnectionState, FleetMachine, Machine, catalog_entry};
use herder_protocol::{
    HostId, HostNeed, PersonInfo, ProjectId, Provider, ProviderLogin, ProviderLoginState, Role,
    SessionStatus, Timestamp,
};

/// A provider's name, as the catalog gives it.
pub fn provider_name(provider: &Provider) -> String {
    catalog_entry(provider).map_or_else(
        || provider.as_str().to_owned(),
        |entry| entry.display_name.to_owned(),
    )
}

/// "a", "a and b", "a, b and c".
pub fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Whether `machine` is a hub, which keeps its machines' sessions rather than running any.
pub fn is_hub(machine: &Machine) -> bool {
    !machine.hosts.is_empty() || machine.hub.is_some()
}

/// The Hub's structure: each hub with the machines that sync to it, then the machines that
/// sync to none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Structure {
    pub hubs: Vec<HubEntry>,
    /// The machines that sync to no hub.
    pub others: Vec<MachineRow>,
}

/// A hub: its name, this browser's connection to it and what it keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubEntry {
    pub host_id: HostId,
    pub name: String,
    pub owner: bool,
    pub connected: bool,
    /// "Connected", "Connecting…", "Offline".
    pub state: String,
    /// "Keeps copies of 7 sessions, your secrets and provider logins".
    pub keeps: String,
    pub machines: Vec<MachineRow>,
    /// The machines it lists that this browser is not signed in to.
    pub unsigned: Vec<FleetMachine>,
}

/// A machine that runs sessions: its name, how it stands, whether you are a member there,
/// and how many sessions run on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineRow {
    pub host_id: HostId,
    pub name: String,
    pub reach: String,
    pub online: bool,
    pub member: bool,
    pub running: usize,
}

impl Structure {
    pub fn new(machines: &[Machine]) -> Self {
        let hubs: Vec<&Machine> = machines.iter().filter(|m| is_hub(m)).collect();
        let heard: Vec<&HostId> = hubs
            .iter()
            .filter(|hub| hub.connection == ConnectionState::Connected)
            .flat_map(|hub| hub.hosts.iter().filter(|h| h.online).map(|h| &h.host_id))
            .collect();
        let mut rows: Vec<MachineRow> = machines
            .iter()
            .filter(|m| !is_hub(m))
            .map(|machine| MachineRow {
                host_id: machine.host_id.clone(),
                name: machine.name.clone(),
                reach: match &machine.connection {
                    ConnectionState::Connected => "Connected".to_owned(),
                    ConnectionState::Connecting => "Connecting…".to_owned(),
                    ConnectionState::Disconnected { .. } if heard.contains(&&machine.host_id) => {
                        "On another network".to_owned()
                    }
                    ConnectionState::Disconnected { .. } => "Offline".to_owned(),
                },
                online: machine.connection == ConnectionState::Connected,
                member: machine.role == Some(Role::Member),
                running: machine
                    .sessions
                    .iter()
                    .filter(|head| head.status == SessionStatus::Running)
                    .count(),
            })
            .collect();
        rows.sort_by_key(|row| row.name.to_lowercase());
        let hubs = hubs
            .into_iter()
            .map(|hub| {
                let (taken, kept) = rows
                    .drain(..)
                    .partition(|row| hub.hosts.iter().any(|h| h.host_id == row.host_id));
                rows = kept;
                HubEntry {
                    host_id: hub.host_id.clone(),
                    name: hub.name.clone(),
                    owner: hub.role == Some(Role::Owner),
                    connected: hub.connection == ConnectionState::Connected,
                    state: connection_word(&hub.connection).to_owned(),
                    keeps: keeps(hub.sessions.len()),
                    machines: taken,
                    unsigned: unsigned(hub, machines),
                }
            })
            .collect();
        Self { hubs, others: rows }
    }
}

/// The machines `hub` lists that this browser, with `machines`, is not signed in to: each by
/// the addresses it says and the route through the hub, to sign in to with its certificate.
/// One that has not said its certificate yet can't be.
pub fn unsigned(hub: &Machine, machines: &[Machine]) -> Vec<FleetMachine> {
    hub.hosts
        .iter()
        .filter(|host| {
            !machines.iter().any(|m| {
                m.host_id == host.host_id || host.fingerprint.as_ref() == Some(&m.fingerprint)
            })
        })
        .filter_map(|host| {
            let fingerprint = host.fingerprint.clone()?;
            let mut hosts = host.addresses.clone();
            hosts.push(format!("hub://{}", hub.host_id));
            Some(FleetMachine {
                name: Some(host.host_name.clone()),
                host_id: Some(host.host_id.clone()),
                ..FleetMachine::at(hosts, fingerprint)
            })
        })
        .collect()
}

/// A connection in a word or two.
fn connection_word(state: &ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connected => "Connected",
        ConnectionState::Connecting => "Connecting…",
        ConnectionState::Disconnected { .. } => "Offline",
    }
}

/// "Keeps copies of 7 sessions, your secrets and provider logins".
fn keeps(sessions: usize) -> String {
    match sessions {
        0 => "Keeps session copies, secrets and provider logins".to_owned(),
        1 => "Keeps a copy of 1 session, your secrets and provider logins".to_owned(),
        n => format!("Keeps copies of {n} sessions, your secrets and provider logins"),
    }
}

/// What a problem's button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Sign the account in again: Providers runs the provider's own login on the machine.
    SignIn,
    /// Ask a Mac to install Apple's developer tools: Apple's installer shows there.
    InstallDeveloperTools { host_id: HostId },
    /// Nothing to press here: the problem's line says what to do.
    Elsewhere,
    /// Remove the machine's own accounts its hub already provides, once confirmed.
    UseHubAccounts { host_id: HostId },
    /// Update herder on these machines when they are idle.
    UpdateHerder(Vec<HostId>),
    /// Update the provider CLIs, under Providers.
    UpdateClis,
}

/// Something on your machines with the one button that deals with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub id: String,
    /// An update, which stops nothing.
    pub suggestion: bool,
    pub title: String,
    pub detail: String,
    /// Its button; empty for none.
    pub action: String,
    pub fix: Fix,
}

/// Whether version `a` is newer than `b`, number by number: "0.21.0" over "0.9.3".
pub fn is_newer(a: &str, b: &str) -> bool {
    let numbers = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['.', '-', '+'])
            .map_while(|part| part.parse().ok())
            .collect()
    };
    numbers(a) > numbers(b)
}

/// Everything to deal with across `machines`, problems first, then updates: a device of
/// yours missing from a machine you own, what a machine lacks to get projects, a signed-out
/// account, accounts its hub provides already, then herder and CLI updates.
pub fn found(machines: &[Machine], devices: &[Device]) -> Vec<Problem> {
    let mut found = missing_devices(machines, devices);
    for machine in machines.iter().filter(|m| m.role == Some(Role::Owner)) {
        // A hub runs no sessions, so gets no projects.
        if !is_hub(machine) {
            found.extend(machine.needs.iter().map(|need| lacks(machine, *need)));
        }
        for account in machine.accounts.iter().filter(|a| a.needs_login.is_some()) {
            let who = account
                .email
                .clone()
                .unwrap_or_else(|| account.label.clone());
            found.push(Problem {
                id: format!("signed-out.{}/{}", machine.host_id, account.account_id),
                suggestion: false,
                title: format!(
                    "{} · {who} is signed out on {}",
                    provider_name(&account.provider),
                    machine.name
                ),
                detail: "Sessions there can’t use it until it signs in again.".to_owned(),
                action: "Sign in…".to_owned(),
                fix: Fix::SignIn,
            });
        }
        let provided: Vec<String> = machine
            .accounts
            .iter()
            .filter(|a| a.provided_by_hub.is_some())
            .map(|a| match (&a.email, &a.endpoint) {
                (Some(email), _) => email.clone(),
                (None, Some(_)) => "Hub proxy".to_owned(),
                (None, None) => a.label.clone(),
            })
            .collect();
        if !provided.is_empty() {
            let accounts = match provided.len() {
                1 => "1 account".to_owned(),
                n => format!("{n} accounts"),
            };
            found.push(Problem {
                id: format!("provided-by-hub.{}", machine.host_id),
                suggestion: false,
                title: format!("{} has {accounts} your hub already provides", machine.name),
                detail: provided.join(", "),
                action: "Use the hub’s…".to_owned(),
                fix: Fix::UseHubAccounts {
                    host_id: machine.host_id.clone(),
                },
            });
        }
    }
    found.extend(herder_update(machines));
    found.extend(cli_updates(machines));
    found
}

/// The connected machines you own that run sessions on a herder older than the newest of
/// theirs, as one update.
fn herder_update(machines: &[Machine]) -> Option<Problem> {
    let owned: Vec<&Machine> = machines
        .iter()
        .filter(|m| {
            m.role == Some(Role::Owner)
                && !is_hub(m)
                && m.connection == ConnectionState::Connected
                && m.herder_version.is_some()
        })
        .collect();
    let newest = owned
        .iter()
        .filter_map(|m| m.herder_version.clone())
        .reduce(|a, b| if is_newer(&b, &a) { b } else { a })?;
    let behind: Vec<&&Machine> = owned
        .iter()
        .filter(|m| {
            m.herder_version
                .as_deref()
                .is_some_and(|v| is_newer(&newest, v))
        })
        .collect();
    if behind.is_empty() {
        return None;
    }
    let mut versions: Vec<&str> = behind
        .iter()
        .filter_map(|m| m.herder_version.as_deref())
        .collect();
    versions.sort_unstable();
    versions.dedup();
    let names = list(&behind.iter().map(|m| m.name.clone()).collect::<Vec<_>>());
    let run = if behind.len() == 1 { "runs" } else { "run" };
    Some(Problem {
        id: "herder-update".to_owned(),
        suggestion: true,
        title: format!("herder {newest} is out"),
        detail: match versions.as_slice() {
            [one] => format!("{names} {run} {one}."),
            _ => format!("{names} {run} an older herder."),
        },
        action: match behind.len() {
            1 => "Update".to_owned(),
            n => format!("Update all ({n})"),
        },
        fix: Fix::UpdateHerder(behind.iter().map(|m| m.host_id.clone()).collect()),
    })
}

/// The provider CLIs herder can update on the machines you own, as one update.
fn cli_updates(machines: &[Machine]) -> Option<Problem> {
    let mut providers = Vec::new();
    let mut hosts = Vec::new();
    let mut count = 0;
    for machine in machines
        .iter()
        .filter(|m| m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected)
    {
        for status in &machine.providers {
            let newer = match (&status.version, &status.latest_version) {
                (Some(version), Some(latest)) => is_newer(latest, version),
                _ => false,
            };
            if status.installed && status.can_update && newer {
                count += 1;
                providers.push(provider_name(&status.provider));
                hosts.push(machine.name.clone());
            }
        }
    }
    if count == 0 {
        return None;
    }
    providers.sort();
    providers.dedup();
    hosts.sort();
    hosts.dedup();
    let has = if count == 1 {
        "has an update"
    } else if providers.len() == 1 {
        "has updates"
    } else {
        "have updates"
    };
    Some(Problem {
        id: "cli-updates".to_owned(),
        suggestion: true,
        title: format!("{} {has}", list(&providers)),
        detail: format!("On {}.", list(&hosts)),
        action: "Open Providers".to_owned(),
        fix: Fix::UpdateClis,
    })
}

/// What `machine` lacks to get a project's code, with Install for Apple's developer tools.
fn lacks(machine: &Machine, need: HostNeed) -> Problem {
    let name = &machine.name;
    let (title, detail, action, fix) = match need {
        HostNeed::DeveloperTools => (
            format!("{name} needs Apple’s developer tools to get projects"),
            format!("Install opens Apple’s installer on {name}. Finish it there, then try again."),
            "Install",
            Fix::InstallDeveloperTools {
                host_id: machine.host_id.clone(),
            },
        ),
        HostNeed::Git => (
            format!("{name} needs git to get projects"),
            format!("Install git on {name} with its package manager, then try again."),
            "",
            Fix::Elsewhere,
        ),
        HostNeed::Github => (
            format!("{name} can’t reach GitHub with SSH"),
            format!(
                "Public projects still clone over HTTPS. For a private one, run gh auth login on \
                 {name}, or add its SSH key to GitHub."
            ),
            "",
            Fix::Elsewhere,
        ),
    };
    Problem {
        id: format!("needs.{}/{need:?}", machine.host_id),
        suggestion: false,
        title,
        detail,
        action: action.to_owned(),
        fix,
    }
}

/// The Hub's header line: "2 need you", or "Everything is set up".
pub fn status(problems: &[Problem]) -> String {
    match problems.iter().filter(|p| !p.suggestion).count() {
        0 => "Everything is set up".to_owned(),
        1 => "1 needs you".to_owned(),
        n => format!("{n} need you"),
    }
}

/// What a device of yours is, by its client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Mac,
    Phone,
    Linux,
    Browser,
    Terminal,
}

/// Each client's name, and the kind of device it runs on.
const KINDS: [(&str, DeviceKind); 6] = [
    ("herder-web", DeviceKind::Browser),
    ("herder-macos", DeviceKind::Mac),
    ("herder-ios", DeviceKind::Phone),
    ("herder-gtk", DeviceKind::Linux),
    ("herder-tui", DeviceKind::Terminal),
    ("herder-cli", DeviceKind::Terminal),
];

/// One kind of device of yours: the browsers, a Mac, an iPhone, the Linux app or terminals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub kind: DeviceKind,
    /// The machines it is signed in to.
    pub on: Vec<HostId>,
    pub last_seen: Option<Timestamp>,
}

impl Device {
    /// "Browsers", "Mac", "iPhone", "Linux", "Terminal".
    pub fn name(&self) -> &'static str {
        match self.kind {
            DeviceKind::Browser => "Browsers",
            DeviceKind::Mac => "Mac",
            DeviceKind::Phone => "iPhone",
            DeviceKind::Linux => "Linux",
            DeviceKind::Terminal => "Terminal",
        }
    }

    /// Whether this browser is one of them.
    pub fn current(&self) -> bool {
        self.kind == DeviceKind::Browser
    }

    /// "On 1 machine", "On 5 machines"; a terminal is on the one it runs on.
    pub fn summary(&self) -> String {
        match (self.kind, self.on.len()) {
            (DeviceKind::Terminal, _) => "Signed in with herder login".to_owned(),
            (_, 1) => "On 1 machine".to_owned(),
            (_, n) => format!("On {n} machines"),
        }
    }
}

/// Your devices, one per kind of client, from what each machine of `people` says of its
/// people, where you are the person each machine knows this browser as. This browser's kind
/// first.
pub fn devices(machines: &[Machine], people: &BTreeMap<HostId, Vec<PersonInfo>>) -> Vec<Device> {
    let mut found: Vec<Device> = Vec::new();
    for (client, kind) in KINDS {
        let mut device = Device {
            kind,
            on: Vec::new(),
            last_seen: None,
        };
        for machine in machines {
            let Some(me) = machine.person_id.as_ref() else {
                continue;
            };
            let mine = people
                .get(&machine.host_id)
                .into_iter()
                .flatten()
                .filter(|info| &info.person_id == me)
                .flat_map(|info| &info.devices)
                .filter(|d| d.client.starts_with(&format!("{client}/")) && !d.host_only);
            for paired in mine {
                if !device.on.contains(&machine.host_id) {
                    device.on.push(machine.host_id.clone());
                }
                device.last_seen = device.last_seen.max(paired.last_seen);
            }
        }
        if device.on.is_empty() {
            continue;
        }
        match found.iter_mut().find(|d| d.kind == kind) {
            // Two clients make one terminal.
            Some(terminal) => {
                for host in device.on {
                    if !terminal.on.contains(&host) {
                        terminal.on.push(host);
                    }
                }
            }
            None => found.push(device),
        }
    }
    found
}

/// Your other apps that are not signed in to every machine you own. A terminal signs in to
/// one machine with `herder login`, and each browser is a device of its own, so neither
/// misses any.
fn missing_devices(machines: &[Machine], devices: &[Device]) -> Vec<Problem> {
    let owned: Vec<&Machine> = machines
        .iter()
        .filter(|m| !is_hub(m) && m.role == Some(Role::Owner))
        .collect();
    devices
        .iter()
        .filter(|d| !matches!(d.kind, DeviceKind::Terminal | DeviceKind::Browser))
        .filter_map(|device| {
            let missing: Vec<String> = owned
                .iter()
                .filter(|m| !device.on.contains(&m.host_id))
                .map(|m| m.name.clone())
                .collect();
            (!missing.is_empty()).then(|| Problem {
                id: format!("device.{:?}", device.kind),
                suggestion: false,
                title: format!("Your {} isn’t on {} yet", device.name(), list(&missing)),
                detail: format!(
                    "Open herder on your {} and sign in to the rest with its Add machine.",
                    device.name()
                ),
                action: String::new(),
                fix: Fix::Elsewhere,
            })
        })
        .collect()
}

/// A span: "3 min", "6 h", "2 d".
pub fn span(seconds: i64) -> String {
    match seconds {
        ..60 => "1 min".to_owned(),
        60..3600 => format!("{} min", seconds / 60),
        3600..86_400 => format!("{} h", seconds / 3600),
        _ => format!("{} d", seconds / 86_400),
    }
}

/// "3 min ago", as a time past is said.
pub fn ago(at: Timestamp, now: Timestamp) -> String {
    let seconds = (now.as_second() - at.as_second()).max(0);
    match seconds {
        ..60 => "now".to_owned(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "1 day ago".to_owned(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

/// "245 MB", as the Mac counts bytes.
pub fn size(bytes: u64) -> String {
    match bytes {
        ..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..1_000_000_000 => format!("{} MB", (bytes + 500_000) / 1_000_000),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

/// How long a host's batches may lag before it is behind.
const TOLERANCE: i64 = 10 * 60;

/// A host a hub backs up, as its page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubHost {
    pub host_id: HostId,
    pub name: String,
    pub online: bool,
    pub sessions: usize,
    /// Its projects with the most sessions, at most three: "trip1 3 · herder 1".
    pub top_projects: String,
    /// "Caught up", "6 h behind".
    pub freshness: String,
}

/// A hub's page's overview: its status line, its counts and its hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubStats {
    /// "Connected · backing up 2 hosts".
    pub status: String,
    /// "7 sessions", "2 idle", "1 archived", "245 MB".
    pub chips: Vec<String>,
    pub hosts: Vec<HubHost>,
}

impl HubStats {
    /// `machine`'s, at `now`; `None` unless it is a hub.
    pub fn new(machine: &Machine, now: Timestamp) -> Option<Self> {
        if !is_hub(machine) {
            return None;
        }
        let count = |status: SessionStatus| {
            machine
                .sessions
                .iter()
                .filter(|head| head.status == status)
                .count()
        };
        let project_name = |id: &ProjectId| {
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
        let mut hosts: Vec<HubHost> = machine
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
                let lag = machine
                    .hub
                    .as_ref()
                    .and_then(|hub| hub.hosts.iter().find(|r| r.host_id == host.host_id))
                    .and_then(|r| r.lag_ms)
                    .map(|ms| i64::try_from(ms / 1000).unwrap_or(i64::MAX));
                let behind = if !host.online {
                    (now.as_second() - host.last_seen.as_second()).max(0)
                } else {
                    lag.filter(|lag| *lag > TOLERANCE).unwrap_or(0)
                };
                HubHost {
                    host_id: host.host_id.clone(),
                    name: host.host_name.clone(),
                    online: host.online,
                    sessions: own.len(),
                    top_projects: projects
                        .iter()
                        .take(3)
                        .map(|(name, count)| format!("{name} {count}"))
                        .collect::<Vec<_>>()
                        .join(" · "),
                    freshness: if behind == 0 {
                        "Caught up".to_owned()
                    } else {
                        format!("{} behind", span(behind))
                    },
                }
            })
            .collect();
        hosts.sort_by_key(|h| h.name.to_lowercase());
        let backing = match hosts.len() {
            1 => "backing up 1 host".to_owned(),
            n => format!("backing up {n} hosts"),
        };
        let mut chips = vec![match machine.sessions.len() {
            1 => "1 session".to_owned(),
            n => format!("{n} sessions"),
        }];
        let idle = count(SessionStatus::Idle);
        if idle > 0 {
            chips.push(format!("{idle} idle"));
        }
        let archived = count(SessionStatus::Archived);
        if archived > 0 {
            chips.push(format!("{archived} archived"));
        }
        chips.extend(machine.hub.as_ref().map(|hub| size(hub.storage_bytes)));
        Some(Self {
            status: format!("{} · {backing}", connection_word(&machine.connection)),
            chips,
            hosts,
        })
    }
}

/// Why `name` cannot name a set of secrets.
pub fn set_name_problem(name: &str) -> Option<&'static str> {
    (!herder_protocol::is_valid_secret_set_name(name)).then_some(
        "A set’s name is lowercase letters, digits and single hyphens, such as prod or \
         coingate-prod.",
    )
}

/// Why `name` cannot name a secret.
pub fn secret_name_problem(name: &str) -> Option<&'static str> {
    (!herder_protocol::is_valid_secret_name(name))
        .then_some("As an environment variable: A–Z, 0–9 and _, such as API_KEY.")
}

/// The providers a hub's proxy signs in to.
pub const LOGIN_PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];

/// A login's name: its label, else its email, else the proxy's name for it.
pub fn login_title(login: &ProviderLogin) -> String {
    login
        .label
        .clone()
        .or_else(|| login.email.clone())
        .unwrap_or_else(|| login.name.clone())
}

/// A login's state, when it isn't in use: "Signed out", "Cooling down until 14:05".
pub fn login_state(login: &ProviderLogin) -> Option<String> {
    let state = match login.state {
        ProviderLoginState::Active => return None,
        ProviderLoginState::CoolingDown => match login.until {
            Some(until) => format!(
                "Cooling down until {}",
                until
                    .to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%H:%M")
            ),
            None => "Cooling down".to_owned(),
        },
        ProviderLoginState::NeedsSignIn => "Signed out".to_owned(),
        ProviderLoginState::Error => "Failing".to_owned(),
        ProviderLoginState::Disabled => "Turned off".to_owned(),
    };
    Some(match &login.message {
        Some(message) if login.state != ProviderLoginState::CoolingDown => {
            format!("{state}: {message}")
        }
        _ => state,
    })
}

/// A login's line under its name: its provider, its email when its name is not it, and
/// whether it is only a fallback.
pub fn login_kind(login: &ProviderLogin) -> String {
    let mut parts = vec![provider_name(&login.provider)];
    if let Some(email) = &login.email
        && login.label.as_ref().is_some_and(|label| label != email)
    {
        parts.push(email.clone());
    }
    if login.fallback {
        parts.push("Only as fallback".to_owned());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn machine(id: &str, name: &str, extra: serde_json::Value) -> Machine {
        let mut value = json!({
            "host_id": id,
            "name": name,
            "addresses": [],
            "address": null,
            "fingerprint": format!("fp-{id}"),
            "connection": "Connected",
            "quality": herder_client_core::ConnectionQuality::default(),
            "role": "owner",
            "user_id": null,
            "person_id": "me",
            "herder_version": null,
            "sessions": [],
            "hosts": [],
            "projects": [],
            "accounts": [],
            "failover": {"pin": false},
            "providers": [],
            "terminals": [],
            "resources": null,
            "session_usage": {},
            "hub": null,
            "skills": null,
            "session_skills": {},
            "update": null,
            "approvals": []
        });
        if let (Some(value), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            for (key, field) in extra {
                value.insert(key.clone(), field.clone());
            }
        }
        serde_json::from_value(value).unwrap_or_else(|err| panic!("a machine: {err}"))
    }

    fn host(id: &str, name: &str, online: bool, fingerprint: Option<&str>) -> serde_json::Value {
        json!({
            "host_id": id, "host_name": name, "online": online,
            "last_seen": "2026-12-22T09:00:00Z", "fingerprint": fingerprint,
            "addresses": ["10.0.0.5:7447"],
        })
    }

    #[test]
    fn each_hub_lists_its_machines_and_the_ones_this_browser_is_not_signed_in_to() {
        let hub = machine(
            "hub",
            "home-hub",
            json!({ "hosts": [
                host("a", "work-mbp", true, Some("fp-a")),
                host("b", "trash-can", true, Some("fp-b")),
                host("c", "old-box", false, None),
            ]}),
        );
        let a = machine("a", "work-mbp", json!({}));
        let lone = machine(
            "z",
            "laptop",
            json!({ "connection": {"Disconnected": {"error": "gone"}}, "role": "member" }),
        );
        let structure = Structure::new(&[hub.clone(), a.clone(), lone]);
        let [entry] = &structure.hubs[..] else {
            panic!("one hub: {structure:?}");
        };
        assert_eq!(entry.name, "home-hub");
        assert_eq!(
            entry.machines.iter().map(|m| &m.name).collect::<Vec<_>>(),
            ["work-mbp"]
        );
        // old-box has said no certificate yet, so it can't be signed in to.
        let [unsigned] = &entry.unsigned[..] else {
            panic!("one unsigned: {:?}", entry.unsigned);
        };
        assert_eq!(unsigned.name.as_deref(), Some("trash-can"));
        assert_eq!(unsigned.hosts, ["10.0.0.5:7447", "hub://hub"]);
        let [other] = &structure.others[..] else {
            panic!("one other: {:?}", structure.others);
        };
        assert_eq!((other.reach.as_str(), other.member), ("Offline", true));
    }

    #[test]
    fn an_older_herder_a_signed_out_account_and_what_a_machine_lacks_need_you() {
        let a = machine(
            "a",
            "trash-can",
            json!({
                "herder_version": "0.20.0",
                "needs": ["git"],
                "accounts": [{
                    "account_id": "claude-1", "provider": "claude", "label": "Work",
                    "email": "ada@example.com", "needs_login": "2026-12-22T09:00:00Z", "usage": [],
                }],
            }),
        );
        let b = machine("b", "work-mbp", json!({ "herder_version": "0.21.0" }));
        let problems = found(&[a, b], &[]);
        let said: Vec<(&str, &str, bool)> = problems
            .iter()
            .map(|p| (p.title.as_str(), p.action.as_str(), p.suggestion))
            .collect();
        assert_eq!(
            said,
            [
                ("trash-can needs git to get projects", "", false),
                (
                    "Claude · ada@example.com is signed out on trash-can",
                    "Sign in…",
                    false
                ),
                ("herder 0.21.0 is out", "Update", true),
            ]
        );
        assert_eq!(problems[2].detail, "trash-can runs 0.20.0.");
        assert_eq!(status(&problems), "2 need you");
        assert_eq!(status(&[]), "Everything is set up");
    }

    #[test]
    fn your_devices_are_one_per_kind_and_an_app_missing_from_a_machine_needs_you() {
        let a = machine("a", "trash-can", json!({}));
        let b = machine("b", "work-mbp", json!({}));
        let device = |id: &str, client: &str| json!({ "device_id": id, "client": client, "paired_at": "2026-11-01T00:00:00Z", "online": true });
        let me = |devices: serde_json::Value| -> PersonInfo {
            serde_json::from_value(json!({
                "person_id": "me", "name": "Ada", "role": "owner", "passkeys": [], "devices": devices,
            }))
            .unwrap_or_else(|err| panic!("a person: {err}"))
        };
        let people = BTreeMap::from([
            (
                HostId::new("a"),
                vec![me(json!([
                    device("d1", "herder-web/0.30.0"),
                    device("d2", "herder-cli/0.30.0")
                ]))],
            ),
            (
                HostId::new("b"),
                vec![me(json!([
                    device("d3", "herder-web/0.30.0"),
                    device("d4", "herder-ios/0.30.0 (Ada’s iPhone)")
                ]))],
            ),
        ]);
        let machines = [a, b];
        let devices = devices(&machines, &people);
        let said: Vec<(&str, String, bool)> = devices
            .iter()
            .map(|d| (d.name(), d.summary(), d.current()))
            .collect();
        assert_eq!(
            said,
            [
                ("Browsers", "On 2 machines".to_owned(), true),
                ("iPhone", "On 1 machine".to_owned(), false),
                ("Terminal", "Signed in with herder login".to_owned(), false),
            ]
        );
        let problems = found(&machines, &devices);
        assert_eq!(problems[0].title, "Your iPhone isn’t on trash-can yet");
    }

    fn head(id: &str, status: SessionStatus) -> serde_json::Value {
        json!(herder_protocol::SessionHead {
            session_id: herder_protocol::SessionId::new(id),
            host_id: Some(HostId::new("a")),
            head_seq: Default::default(),
            status,
            parent: None,
            parent_host: None,
            task: None,
            title: None,
            summary: None,
            project_id: Some(ProjectId::new("github.com/x/trip")),
            chat: false,
            account_id: herder_protocol::AccountId::new("a"),
            children_need_you: 0,
            queue: Vec::new(),
            threads: Vec::new(),
            origin: None,
            personal_agent: None,
            schedule_run: None,
        })
    }

    #[test]
    fn a_hubs_page_counts_its_sessions_and_says_how_current_each_host_is() {
        let hub = machine(
            "hub",
            "home-hub",
            json!({
                "hosts": [host("a", "work-mbp", true, None), host("b", "laptop", false, None)],
                "sessions": [
                    head("s1", SessionStatus::Idle),
                    head("s2", SessionStatus::Archived),
                ],
                "hub": {"sessions": 2, "events": 9, "storage_bytes": 2_400_000, "hosts": []},
            }),
        );
        let now: Timestamp = "2026-12-22T15:00:00Z".parse().unwrap_or_else(|_| panic!());
        let stats = HubStats::new(&hub, now).unwrap_or_else(|| panic!("a hub"));
        assert_eq!(stats.status, "Connected · backing up 2 hosts");
        assert_eq!(stats.chips, ["2 sessions", "1 idle", "1 archived", "2 MB"]);
        let said: Vec<(&str, &str, &str)> = stats
            .hosts
            .iter()
            .map(|h| {
                (
                    h.name.as_str(),
                    h.top_projects.as_str(),
                    h.freshness.as_str(),
                )
            })
            .collect();
        assert_eq!(
            said,
            [
                ("laptop", "", "6 h behind"),
                ("work-mbp", "trip 2", "Caught up")
            ]
        );
    }

    #[test]
    fn versions_compare_as_numbers_and_names_list_in_words() {
        assert!(is_newer("0.21.0", "0.9.3"));
        assert!(!is_newer("0.21.0", "0.21.0"));
        assert_eq!(
            list(&["a".to_owned(), "b".to_owned(), "c".to_owned()]),
            "a, b and c"
        );
        assert_eq!(set_name_problem("prod"), None);
        assert!(set_name_problem("Prod").is_some());
        assert_eq!(secret_name_problem("API_KEY"), None);
        assert!(secret_name_problem("api-key").is_some());
    }

    #[test]
    fn a_login_says_its_name_kind_and_state() {
        let login: ProviderLogin = serde_json::from_value(json!({
            "name": "claude-ada@example.com.json", "provider": "claude", "label": "Work",
            "email": "ada@example.com", "fallback": true, "usage": [], "pin": "p1",
            "state": "needs_sign_in", "message": "token revoked",
        }))
        .unwrap_or_else(|err| panic!("a login: {err}"));
        assert_eq!(login_title(&login), "Work");
        assert_eq!(
            login_kind(&login),
            "Claude · ada@example.com · Only as fallback"
        );
        assert_eq!(
            login_state(&login).as_deref(),
            Some("Signed out: token revoked")
        );
    }
}
