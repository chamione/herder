//! People, devices and passkeys as the web app shows them: everyone across the fleet, one
//! person per person, as the Mac app's `Directory`; you, with your passkeys and devices, as its
//! `You`; and the links and codes another device's approval starts from. Merged from what each
//! machine says of its people (`list_people`).

use std::collections::{BTreeMap, HashMap};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    DeviceCard, DeviceId, HostId, PasskeyChallenge, PasskeyKey, PersonId, PersonInfo, Role,
    Timestamp, UserDevice,
};

/// This app's client name, as its pairings carry it.
pub const THIS_CLIENT: &str = "herder-web";

/// A machine or hub, a column of the grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub id: HostId,
    pub name: String,
    /// Hubs keep backups and secrets; a member has nothing to do on one.
    pub hub: bool,
}

/// A person and their role on each machine they can use; a machine they cannot is missing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: PersonId,
    pub name: String,
    pub roles: BTreeMap<HostId, Role>,
}

/// What a device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Mac,
    Phone,
    /// The Linux app.
    Linux,
    /// A browser, the web app.
    Browser,
    /// A terminal signed in with `herder login`.
    Terminal,
}

/// Each client's name, and the kind of device it runs on.
const KINDS: [(&str, Kind); 6] = [
    ("herder-macos", Kind::Mac),
    ("herder-ios", Kind::Phone),
    ("herder-gtk", Kind::Linux),
    (THIS_CLIENT, Kind::Browser),
    ("herder-tui", Kind::Terminal),
    ("herder-cli", Kind::Terminal),
];

/// A device of a person: one per kind of client and name its app gives it, as each machine
/// pairs a device of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Its client, with its name: `herder-web (Firefox on Linux)`.
    pub id: String,
    pub kind: Kind,
    /// The name its app gives it, "Firefox on Linux"; none for a terminal, or an app that
    /// names none.
    pub name: Option<String>,
    pub last_seen: Option<Timestamp>,
    /// The device showing this.
    pub current: bool,
    /// Its pairing on each machine, to sign it out of every one.
    pub paired: BTreeMap<HostId, Vec<DeviceId>>,
    /// The device as your hub knows it, which a machine of yours trusts to turn the machine on
    /// for it (`trust_device`); none for one your hub does not know.
    pub card: Option<DeviceCard>,
}

impl Device {
    /// "This browser", "Firefox on Linux", "Mac", "Terminal".
    pub fn title(&self) -> String {
        if self.current {
            return match self.kind {
                Kind::Browser => "This browser",
                Kind::Mac => "This Mac",
                Kind::Phone => "This iPhone",
                Kind::Linux => "This computer",
                Kind::Terminal => "This terminal",
            }
            .to_owned();
        }
        self.name.clone().unwrap_or_else(|| {
            match self.kind {
                Kind::Mac => "Mac",
                Kind::Phone => "iPhone",
                Kind::Linux => "Linux",
                Kind::Browser => "Browser",
                Kind::Terminal => "Terminal",
            }
            .to_owned()
        })
    }

    /// The glyph of its kind.
    pub fn glyph(&self) -> &'static str {
        match self.kind {
            Kind::Mac | Kind::Linux => "▭",
            Kind::Phone => "▯",
            Kind::Browser => "◎",
            Kind::Terminal => "›_",
        }
    }

    /// "today", "just now", "3 hours ago", "4 days ago"; "not yet" for a device never seen.
    pub fn seen(&self, now: Timestamp) -> String {
        let Some(seen) = self.last_seen else {
            return "not yet".to_owned();
        };
        if self.current {
            return "today".to_owned();
        }
        let hours = now.duration_since(seen).as_secs().max(0) / 3600;
        match hours {
            0 => "just now".to_owned(),
            1 => "1 hour ago".to_owned(),
            2..=23 => format!("{hours} hours ago"),
            24..=47 => "yesterday".to_owned(),
            _ => format!("{} days ago", hours / 24),
        }
    }
}

/// A person's role across the fleet, as their row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FleetRole {
    Owner,
    Member,
    Custom,
}

impl FleetRole {
    pub fn title(self) -> &'static str {
        match self {
            Self::Owner => "Owner",
            Self::Member => "Member",
            Self::Custom => "Custom",
        }
    }
}

/// Everyone across the fleet: you with your devices, then your teammates, each with a role on
/// each machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Directory {
    pub columns: Vec<Column>,
    pub me: Person,
    pub devices: Vec<Device>,
    pub teammates: Vec<Person>,
    /// Each teammate's devices.
    pub their_devices: HashMap<PersonId, Vec<Device>>,
}

/// The people each machine lists, by machine.
pub type People = BTreeMap<HostId, Vec<PersonInfo>>;

/// You: the person the machines say this device acts for, the one most of them name.
pub fn me(machines: &[Machine]) -> Option<PersonId> {
    let mut votes: BTreeMap<&PersonId, usize> = BTreeMap::new();
    for id in machines.iter().filter_map(|m| m.person_id.as_ref()) {
        *votes.entry(id).or_default() += 1;
    }
    votes
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(id, _)| id.clone())
}

/// Whether `machine` is a hub, where a member has nothing to do.
pub fn is_hub(machine: &Machine) -> bool {
    !machine.hosts.is_empty() || machine.hub.is_some()
}

impl Directory {
    /// The fleet's people from each machine's, one person per person id; `this_name` is the
    /// name this browser gives itself. `None` until a machine lists its people.
    pub fn new(machines: &[Machine], people: &People, this_name: &str) -> Option<Self> {
        if people.is_empty() {
            return None;
        }
        let columns: Vec<Column> = machines
            .iter()
            .filter(|m| people.contains_key(&m.host_id))
            .map(|m| Column {
                id: m.host_id.clone(),
                name: m.name.clone(),
                hub: is_hub(m),
            })
            .collect();
        let me = me(machines);
        let mut found: HashMap<PersonId, Person> = HashMap::new();
        let mut order: Vec<PersonId> = Vec::new();
        for column in &columns {
            for info in people.get(&column.id).into_iter().flatten() {
                let person = found.entry(info.person_id.clone()).or_insert_with(|| {
                    order.push(info.person_id.clone());
                    Person {
                        id: info.person_id.clone(),
                        name: info.name.clone(),
                        roles: BTreeMap::new(),
                    }
                });
                person.roles.insert(column.id.clone(), info.role);
            }
        }
        let mine = me
            .as_ref()
            .and_then(|me| found.get(me).cloned())
            .unwrap_or_else(|| Person {
                id: me.clone().unwrap_or_else(|| PersonId::new("")),
                name: "You".to_owned(),
                roles: BTreeMap::new(),
            });
        let hubs: Vec<&HostId> = columns.iter().filter(|c| c.hub).map(|c| &c.id).collect();
        let paired = |person: &PersonId| -> Vec<(HostId, UserDevice)> {
            columns
                .iter()
                .flat_map(|column| {
                    people
                        .get(&column.id)
                        .into_iter()
                        .flatten()
                        .filter(|info| &info.person_id == person)
                        .flat_map(|info| {
                            info.devices.iter().map(|d| (column.id.clone(), d.clone()))
                        })
                })
                .collect()
        };
        let teammates: Vec<Person> = order
            .iter()
            .filter(|id| **id != mine.id)
            .filter_map(|id| found.get(id).cloned())
            .collect();
        let their_devices = teammates
            .iter()
            .map(|p| (p.id.clone(), devices(&paired(&p.id), &hubs, None)))
            .collect();
        Some(Self {
            devices: devices(&paired(&mine.id), &hubs, Some(this_name)),
            columns,
            me: mine,
            teammates,
            their_devices,
        })
    }

    /// You, then your teammates.
    pub fn everyone(&self) -> Vec<Person> {
        let mut everyone = vec![self.me.clone()];
        everyone.extend(self.teammates.iter().cloned());
        everyone
    }

    /// `person`'s devices: yours, or a teammate's.
    pub fn devices_of(&self, person: &Person) -> Vec<Device> {
        if person.id == self.me.id {
            self.devices.clone()
        } else {
            self.their_devices
                .get(&person.id)
                .cloned()
                .unwrap_or_default()
        }
    }

    /// The directory of one machine: its column, and the people who can use it.
    pub fn only(mut self, host: &HostId) -> Self {
        self.columns.retain(|c| &c.id == host);
        self.teammates.retain(|p| p.roles.contains_key(host));
        self
    }

    /// The machines that run sessions, where a member has something to do.
    fn hosts(&self) -> impl Iterator<Item = &Column> {
        self.columns.iter().filter(|c| !c.hub)
    }

    /// Owner when they own every machine, member when they are a member of every one that runs
    /// sessions, and custom for anything narrower or mixed.
    pub fn fleet_role(&self, person: &Person) -> FleetRole {
        let role = |c: &Column| person.roles.get(&c.id).copied();
        if !self.columns.is_empty() && self.columns.iter().all(|c| role(c) == Some(Role::Owner)) {
            return FleetRole::Owner;
        }
        if self.hosts().next().is_some()
            && self.hosts().all(|c| role(c) == Some(Role::Member))
            && !self.columns.iter().any(|c| role(c) == Some(Role::Owner))
        {
            return FleetRole::Member;
        }
        FleetRole::Custom
    }

    /// The line under a person's name: "Owner of every machine", "All machines", "Owner on
    /// devbox · member elsewhere".
    pub fn scope(&self, person: &Person) -> String {
        match self.fleet_role(person) {
            FleetRole::Owner => return "Owner of every machine".to_owned(),
            FleetRole::Member => return "All machines".to_owned(),
            FleetRole::Custom => {}
        }
        let role = |c: &&Column| person.roles.get(&c.id).copied();
        let owned: Vec<String> = self
            .columns
            .iter()
            .filter(|c| role(c) == Some(Role::Owner))
            .map(|c| c.name.clone())
            .collect();
        let member: Vec<&Column> = self
            .hosts()
            .filter(|c| role(c) == Some(Role::Member))
            .collect();
        let names = |cs: &[&Column]| cs.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        match (owned.is_empty(), member.is_empty()) {
            (true, true) => "No machines yet".to_owned(),
            (true, false) => format!("Member on {}", list(&names(&member))),
            (false, true) => format!("Owner on {}", list(&owned)),
            (false, false) => {
                let elsewhere: Vec<&Column> = self
                    .hosts()
                    .filter(|c| role(c) != Some(Role::Owner))
                    .collect();
                if member == elsewhere {
                    format!("Owner on {} · member elsewhere", list(&owned))
                } else {
                    format!(
                        "Owner on {} · member on {}",
                        list(&owned),
                        list(&names(&member))
                    )
                }
            }
        }
    }

    /// The line under a person's row: where they can do what when it differs per machine,
    /// else how many devices they use, which tells two people of one name apart.
    pub fn subtitle(&self, person: &Person) -> String {
        if self.fleet_role(person) == FleetRole::Custom {
            return self.scope(person);
        }
        count(self.devices_of(person).len(), "device", "No devices yet")
    }

    /// "Member on all your machines · 2 devices".
    pub fn summary(&self, person: &Person) -> String {
        let role = match self.fleet_role(person) {
            FleetRole::Owner => "Owner on all your machines",
            FleetRole::Member => "Member on all your machines",
            FleetRole::Custom => "Different per machine",
        };
        match self.devices_of(person).len() {
            0 => role.to_owned(),
            n => format!("{role} · {}", count(n, "device", "")),
        }
    }

    /// The machines a change of role for everyone covers: all of them for an owner, those that
    /// run sessions for a member, as a member has nothing to do on a hub.
    pub fn columns_for(&self, role: Option<Role>) -> Vec<Column> {
        self.columns
            .iter()
            .filter(|c| !c.hub || role != Some(Role::Member))
            .cloned()
            .collect()
    }
}

/// "1 device", "3 devices", or `none` for none.
pub fn count(n: usize, one: &str, none: &str) -> String {
    match n {
        0 => none.to_owned(),
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    }
}

/// "a", "a and b", "a, b and c".
pub fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The name in `client`, as an app gives it: "Firefox on Linux" of
/// "herder-web/0.30.0 (Firefox on Linux)"; none without one.
pub fn device_name(client: &str) -> Option<String> {
    let inner = client.strip_suffix(')')?;
    let open = inner.find('(')?;
    let name = inner[open + 1..].trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The devices of `paired`, one per kind of client and name; a terminal's clients make one.
/// This device, with `this_name`, is the browser of that name, else the unnamed one.
fn devices(
    paired: &[(HostId, UserDevice)],
    hubs: &[&HostId],
    this_name: Option<&str>,
) -> Vec<Device> {
    let mut found: Vec<Device> = Vec::new();
    for (client, kind) in KINDS {
        let mine: Vec<&(HostId, UserDevice)> = paired
            .iter()
            .filter(|(_, d)| d.client.starts_with(&format!("{client}/")) && !d.host_only)
            .collect();
        let mut named: BTreeMap<Option<String>, Vec<&(HostId, UserDevice)>> = BTreeMap::new();
        for pair in mine {
            let name = (kind != Kind::Terminal)
                .then(|| device_name(&pair.1.client))
                .flatten();
            named.entry(name).or_default().push(pair);
        }
        let this = (kind == Kind::Browser)
            .then_some(this_name)
            .flatten()
            .map(|name| {
                if named.contains_key(&Some(name.to_owned())) {
                    Some(name.to_owned())
                } else {
                    None
                }
            });
        for (name, group) in named {
            let mut on: BTreeMap<HostId, Vec<DeviceId>> = BTreeMap::new();
            for (host, device) in &group {
                on.entry(host.clone())
                    .or_default()
                    .push(device.device_id.clone());
            }
            let card = group
                .iter()
                .find(|(host, d)| hubs.contains(&host) && !d.fingerprint.is_empty())
                .map(|(_, d)| DeviceCard {
                    fingerprint: d.fingerprint.clone(),
                    client: d.client.clone(),
                });
            let last_seen = group.iter().filter_map(|(_, d)| d.last_seen).max();
            if kind == Kind::Terminal
                && let Some(terminal) = found.iter_mut().find(|d| d.kind == Kind::Terminal)
            {
                for (host, ids) in on {
                    terminal.paired.entry(host).or_default().extend(ids);
                }
                continue;
            }
            found.push(Device {
                id: name
                    .as_ref()
                    .map_or_else(|| client.to_owned(), |name| format!("{client} ({name})")),
                kind,
                current: this.as_ref() == Some(&name),
                name,
                last_seen,
                paired: on,
                card,
            });
        }
    }
    // This device first.
    found.sort_by_key(|device| !device.current);
    found
}

/// One of your passkeys, as the machines that know it list it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passkey {
    pub key: PasskeyKey,
    /// The machines that know you by it.
    pub machines: Vec<Column>,
    /// Those of them that know you by it alone: removing it there would lock you out, so they
    /// keep it.
    pub only: Vec<Column>,
}

impl Passkey {
    pub fn id(&self) -> &str {
        &self.key.credential_id
    }

    /// "1Password", from the AAGUID of the authenticator that made it.
    pub fn store(&self) -> Option<&'static str> {
        store(self.key.aaguid.as_deref())
    }

    /// "1Password", or "Passkey" when the machines were not told where it is kept.
    pub fn title(&self) -> String {
        self.store().unwrap_or("Passkey").to_owned()
    }
}

/// You, across the machines you are on: your passkeys and your devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct You {
    pub person: Person,
    /// The machines you are on.
    pub columns: Vec<Column>,
    pub passkeys: Vec<Passkey>,
    pub devices: Vec<Device>,
}

impl You {
    /// You from `directory`, with your passkeys as each machine lists them in `people`.
    pub fn new(directory: &Directory, people: &People) -> Self {
        let me = directory.me.clone();
        let columns: Vec<Column> = directory
            .columns
            .iter()
            .filter(|c| me.roles.contains_key(&c.id))
            .cloned()
            .collect();
        let mut passkeys: Vec<Passkey> = Vec::new();
        for column in &columns {
            let Some(mine) = people
                .get(&column.id)
                .and_then(|listed| listed.iter().find(|p| p.person_id == me.id))
            else {
                continue;
            };
            for key in &mine.passkeys {
                let at = match passkeys
                    .iter()
                    .position(|p| p.key.credential_id == key.credential_id)
                {
                    Some(at) => at,
                    None => {
                        passkeys.push(Passkey {
                            key: key.clone(),
                            machines: Vec::new(),
                            only: Vec::new(),
                        });
                        passkeys.len() - 1
                    }
                };
                let passkey = &mut passkeys[at];
                // A machine added to before daemons kept these may lack them; another has them.
                if passkey.key.aaguid.is_none() {
                    passkey.key.aaguid.clone_from(&key.aaguid);
                }
                if let Some(added) = key.added_at
                    && passkey.key.added_at.is_none_or(|was| added < was)
                {
                    passkey.key.added_at = Some(added);
                }
                passkey.machines.push(column.clone());
                if mine.passkeys.len() == 1 {
                    passkey.only.push(column.clone());
                }
            }
        }
        passkeys.sort_by_key(|p| p.key.added_at);
        Self {
            person: me,
            columns,
            passkeys,
            devices: directory.devices.clone(),
        }
    }

    /// "Owner of 5 machines", "Owner of 3 machines · member of 2", "Member of 2 machines".
    pub fn roles(&self) -> String {
        let owned = self
            .columns
            .iter()
            .filter(|c| self.person.roles.get(&c.id) == Some(&Role::Owner))
            .count();
        let member = self.columns.len() - owned;
        match (owned, member) {
            (0, 0) => "On no machines yet".to_owned(),
            (_, 0) => format!("Owner of {}", machines(owned)),
            (0, _) => format!("Member of {}", machines(member)),
            _ => format!("Owner of {} · member of {member}", machines(owned)),
        }
    }

    /// Whether losing one passkey still leaves you a way in.
    pub fn covered(&self) -> bool {
        self.passkeys.len() >= 2
    }

    /// "2 passkeys in 2 places, and 3 devices."
    pub fn coverage(&self) -> String {
        let stores: Vec<&str> = self.passkeys.iter().filter_map(Passkey::store).collect();
        let keys = count(self.passkeys.len(), "passkey", "No passkeys");
        let devices = count(self.devices.len(), "device", "no devices");
        let mut places = stores.clone();
        places.sort_unstable();
        places.dedup();
        if stores.len() == self.passkeys.len() && places.len() > 1 {
            format!("{keys} in {} places, and {devices}.", places.len())
        } else {
            format!("{keys} and {devices}.")
        }
    }

    /// "on 5 machines", or "on 3 of 5 machines" when some do not know it.
    pub fn reach(&self, on: usize) -> String {
        if on == self.columns.len() {
            format!("on {}", machines(on))
        } else {
            format!("on {on} of {}", machines(self.columns.len()))
        }
    }

    /// The passkey row's line: "this browser", its id when another is kept in the same place,
    /// when it was added, and its reach when some machines do not know it.
    pub fn summary(&self, passkey: &Passkey) -> String {
        let shared = self
            .passkeys
            .iter()
            .filter(|p| p.store() == passkey.store())
            .count()
            > 1;
        let mut parts = Vec::new();
        if shared {
            parts.push(short(passkey.id()));
        }
        if let Some(added) = passkey.key.added_at {
            parts.push(format!("added {}", day(added)));
        }
        if passkey.machines.len() < self.columns.len() {
            parts.push(self.reach(passkey.machines.len()));
        }
        parts.join(" · ")
    }

    /// The device row's line: "on 5 machines" for this browser, "on 5 machines · seen 2 hours
    /// ago" for another, or for a terminal "herder login · 1 machine".
    pub fn device_summary(&self, device: &Device, now: Timestamp) -> String {
        let reach = if device.kind == Kind::Terminal {
            format!("herder login · {}", machines(device.paired.len()))
        } else {
            self.reach(device.paired.len())
        };
        if device.current {
            reach
        } else {
            format!("{reach} · seen {}", device.seen(now))
        }
    }

    /// The passkeys that stay once `passkey` is gone, as a sentence.
    pub fn after_removing(&self, passkey: &Passkey) -> String {
        let others: Vec<&Passkey> = self
            .passkeys
            .iter()
            .filter(|p| p.id() != passkey.id())
            .collect();
        if others.is_empty() {
            return "This is your only passkey, so it can't be removed. Add another first."
                .to_owned();
        }
        let plural = if others.len() > 1 { "s" } else { "" };
        let mut stores: Vec<String> = others
            .iter()
            .filter_map(|p| p.store().map(str::to_owned))
            .collect();
        let named = stores.len() == others.len();
        stores.sort();
        stores.dedup();
        let still = if named {
            format!(
                "You'll still sign in with your {} passkey{plural}.",
                list(&stores)
            )
        } else {
            format!("You'll still sign in with your other passkey{plural}.")
        };
        let forget = if passkey.only.is_empty() {
            " Every machine forgets this one.".to_owned()
        } else {
            let names: Vec<String> = passkey.only.iter().map(|c| c.name.clone()).collect();
            let (knows, keeps) = if names.len() == 1 {
                ("knows", "it keeps")
            } else {
                ("know", "they keep")
            };
            format!(
                " {} {knows} you by this one alone, so {keeps} it until you add another there.",
                list(&names)
            )
        };
        still + &forget
    }
}

/// "1 machine", "3 machines".
pub fn machines(n: usize) -> String {
    if n == 1 {
        "1 machine".to_owned()
    } else {
        format!("{n} machines")
    }
}

/// "in 9 min", "in 24 hours", or "now" once `seconds` have run out.
pub fn expires_in(seconds: i64) -> String {
    match seconds {
        ..=0 => "now".to_owned(),
        1..120 => "in 1 min".to_owned(),
        120..7200 => format!("in {} min", seconds / 60),
        _ => format!("in {} hours", (seconds + 1800) / 3600),
    }
}

/// "7Q2F…K9F9": a credential id, short.
pub fn short(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 10 {
        return id.to_owned();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// "Nov 11".
pub fn day(at: Timestamp) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // RFC 3339: 2026-11-11T09:00:00Z.
    let text = at.to_string();
    let month = text
        .get(5..7)
        .and_then(|m| m.parse::<usize>().ok())
        .and_then(|m| MONTHS.get(m.wrapping_sub(1)));
    let date = text.get(8..10).and_then(|d| d.parse::<u8>().ok());
    match (month, date) {
        (Some(month), Some(date)) => format!("{month} {date}"),
        _ => text,
    }
}

/// Where a passkey is kept, from the AAGUID of the authenticator that made it, for the ones
/// people use most.
pub fn store(aaguid: Option<&str>) -> Option<&'static str> {
    const KNOWN: [(&str, &str); 17] = [
        ("fbfc3007-154e-4ecc-8c0b-6e020557d7bd", "Apple Passwords"),
        ("dd4ec289-e01d-41c9-bb89-70fa845d4bf2", "Apple Passwords"),
        ("bada5566-a7aa-401f-bd96-45619a55120d", "1Password"),
        ("d548826e-79b4-db40-a3d8-11116f7e8349", "Bitwarden"),
        (
            "ea9b8d66-4d01-1d21-3ce4-b6b48cb575d4",
            "Google Password Manager",
        ),
        ("adce0002-35bc-c60a-648b-0b25f1f05503", "Chrome on Mac"),
        ("531126d6-e717-415c-9320-3d9aa6981239", "Dashlane"),
        ("b84e4048-15dc-4dd0-8640-f4f60813c8af", "NordPass"),
        ("0ea242b4-43c4-4a1b-8b17-dd6d0b6baec6", "Keeper"),
        ("50726f74-6f6e-5061-7373-50726f746f6e", "Proton Pass"),
        ("fdb141b2-5d84-443e-8a35-4698c205a502", "KeePassXC"),
        ("08987058-cadc-4b81-b6e1-30de50dcbe96", "Windows Hello"),
        ("ee882879-721c-4913-9775-3dfcce97072a", "YubiKey"),
        ("2fc0579f-8113-47ea-b116-bb5a8db9202a", "YubiKey"),
        ("cb69481e-8ff7-4039-93ec-0a2729a154a8", "YubiKey"),
        ("a4e9fc6d-4cbe-4758-b8ba-37598bb5bbaa", "YubiKey"),
        ("149a2021-8ef6-4133-96b8-81f8d5b7f1f5", "YubiKey"),
    ];
    let aaguid = aaguid?.to_ascii_lowercase();
    KNOWN
        .iter()
        .find(|(id, _)| *id == aaguid)
        .map(|(_, name)| *name)
}

/// One passkey challenge over each of `challenges`, one after the other, which one assertion
/// signs for them all, as a claim's and a merge's do.
pub fn batch(challenges: &[PasskeyChallenge]) -> Result<PasskeyChallenge, String> {
    let first = challenges.first().ok_or("No machine sent a challenge.")?;
    let mut bytes = Vec::new();
    for challenge in challenges {
        bytes.extend(
            URL_SAFE_NO_PAD
                .decode(challenge.challenge.trim_end_matches('='))
                .map_err(|_| "A machine sent a challenge that is not base64url.".to_owned())?,
        );
    }
    Ok(PasskeyChallenge {
        rp_id: first.rp_id.clone(),
        challenge: URL_SAFE_NO_PAD.encode(bytes),
        expires_at: challenges
            .iter()
            .map(|c| c.expires_at)
            .min()
            .unwrap_or(first.expires_at),
        allow_credentials: Vec::new(),
    })
}

/// A machine's invite, minted for the link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Minted {
    /// Where to reach it: the addresses this browser reaches it at first, then the machine's.
    pub hosts: Vec<String>,
    pub fingerprint: String,
    pub invite: String,
    pub name: String,
    pub expires_at: Option<Timestamp>,
}

/// The `herder://invite` link of `machines`, as the apps make it.
pub fn invite_link(
    machines: &[Minted],
    owner: bool,
    by: Option<&str>,
    label: Option<&str>,
) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(by) = by.filter(|by| !by.is_empty()) {
        query.append_pair("by", by);
    }
    if let Some(label) = label.filter(|label| !label.is_empty()) {
        query.append_pair("for", label);
    }
    query.append_pair("role", if owner { "owner" } else { "member" });
    for machine in machines {
        for host in &machine.hosts {
            query.append_pair("host", host);
        }
        query.append_pair("fp", &machine.fingerprint);
        query.append_pair("invite", &machine.invite);
        if !machine.name.is_empty() {
            query.append_pair("name", &machine.name);
        }
    }
    format!("herder://invite?{}", query.finish())
}

/// The machines you can invite to: those you own, connected, not hubs.
pub fn invitable(machines: &[Machine]) -> Vec<&Machine> {
    machines
        .iter()
        .filter(|m| {
            m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected && !is_hub(m)
        })
        .collect()
}

/// What a role lets someone do, in one line.
pub fn meaning(owner: bool) -> &'static str {
    if owner {
        "Can do everything, terminals and secrets included."
    } else {
        "Drives sessions. Never gets a terminal."
    }
}

/// "K7Q · 4PD": a code in two halves, as the terminal prints it.
pub fn halves(code: &str) -> String {
    let code: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if code.len() < 4 {
        return code;
    }
    let (a, b) = code.split_at(code.len().div_ceil(2));
    format!("{a} · {b}")
}

/// "ab12 9f3c … e07d": enough of a fingerprint to compare at a glance.
pub fn short_fingerprint(fingerprint: &str) -> String {
    let hex: String = fingerprint
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if hex.len() <= 12 {
        return hex;
    }
    format!("{} {} … {}", &hex[..4], &hex[4..8], &hex[hex.len() - 4..])
}

/// A browser's `herder://browser?host=…&code=…` link: the web hostname it signs in to and the
/// code it shows.
pub fn browser_link(text: &str) -> Option<(String, String)> {
    let query = text.trim().strip_prefix("herder://browser?")?;
    let (mut host, mut code) = (None, None);
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*key {
            "host" if !value.is_empty() => host = Some(value.into_owned()),
            "code" if !value.is_empty() => code = Some(value.into_owned()),
            _ => {}
        }
    }
    Some((host?, code?))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::paste::{self, Pasted};

    fn machine(id: &str, name: &str, person: Option<&str>) -> Machine {
        serde_json::from_value(json!({
            "host_id": id, "name": name, "addresses": [], "address": null, "fingerprint": "",
            "connection": "Connected", "quality": herder_client_core::ConnectionQuality::default(),
            "role": "owner", "user_id": null, "person_id": person, "herder_version": null,
            "sessions": [], "hosts": [], "projects": [], "accounts": [], "failover": {"pin": false},
            "providers": [], "terminals": [], "resources": null, "session_usage": {}, "hub": null,
            "skills": null, "session_skills": {}, "update": null, "approvals": []
        }))
        .unwrap_or_else(|err| panic!("a machine: {err}"))
    }

    fn person(
        id: &str,
        name: &str,
        role: &str,
        keys: &[&str],
        devices: serde_json::Value,
    ) -> PersonInfo {
        let passkeys: Vec<serde_json::Value> = keys
            .iter()
            .map(|id| {
                let (id, aaguid, added) = match *id {
                    "apple" => (
                        id,
                        "fbfc3007-154e-4ecc-8c0b-6e020557d7bd",
                        "2026-10-03T09:00:00Z",
                    ),
                    _ => (
                        id,
                        "bada5566-a7aa-401f-bd96-45619a55120d",
                        "2026-11-11T09:00:00Z",
                    ),
                };
                json!({"credential_id": id, "public_key": "", "aaguid": aaguid, "added_at": added})
            })
            .collect();
        serde_json::from_value(json!({
            "person_id": id, "name": name, "role": role, "passkeys": passkeys, "devices": devices,
        }))
        .unwrap_or_else(|err| panic!("a person: {err}"))
    }

    fn device(id: &str, client: &str) -> serde_json::Value {
        json!({ "device_id": id, "client": client, "fingerprint": "", "paired_at": "2026-11-01T00:00:00Z", "online": true })
    }

    fn fleet() -> (Vec<Machine>, People) {
        let machines = vec![
            machine("a", "devbox", Some("me")),
            machine("b", "studio", Some("me")),
        ];
        let people = People::from([
            (
                HostId::new("a"),
                vec![
                    person(
                        "me",
                        "Robin",
                        "owner",
                        &["apple", "one"],
                        json!([
                            device("d1", "herder-web/0.30 (Firefox on Linux)"),
                            device("d2", "herder-macos/0.30 (Studio Mac)"),
                            device("d3", "herder-tui/0.30"),
                        ]),
                    ),
                    person(
                        "sam",
                        "Sam",
                        "member",
                        &[],
                        json!([device("s1", "herder-ios/0.30")]),
                    ),
                ],
            ),
            (
                HostId::new("b"),
                vec![
                    person(
                        "me",
                        "Robin",
                        "owner",
                        &["apple"],
                        json!([device("d4", "herder-web/0.30 (Firefox on Linux)")]),
                    ),
                    person("sam", "Sam", "owner", &[], json!([])),
                ],
            ),
        ]);
        (machines, people)
    }

    #[test]
    fn the_directory_has_you_your_devices_and_your_teammates() {
        let (machines, people) = fleet();
        let directory = Directory::new(&machines, &people, "Firefox on Linux").unwrap();
        assert_eq!(directory.me.name, "Robin");
        let devices: Vec<(String, usize)> = directory
            .devices
            .iter()
            .map(|d| (d.title(), d.paired.len()))
            .collect();
        assert_eq!(
            devices,
            [
                ("This browser".to_owned(), 2),
                ("Studio Mac".to_owned(), 1),
                ("Terminal".to_owned(), 1)
            ]
        );
        let sam = &directory.teammates[0];
        assert_eq!(directory.fleet_role(&directory.me), FleetRole::Owner);
        assert_eq!(directory.fleet_role(sam), FleetRole::Custom);
        assert_eq!(
            directory.subtitle(sam),
            "Owner on studio · member elsewhere"
        );
        assert_eq!(directory.devices_of(sam)[0].title(), "iPhone");
        let only = directory.clone().only(&HostId::new("a"));
        assert_eq!(only.columns.len(), 1);
        assert_eq!(only.fleet_role(&only.teammates[0]), FleetRole::Member);
        assert_eq!(
            only.summary(&only.teammates[0]),
            "Member on all your machines · 1 device"
        );
    }

    #[test]
    fn you_have_your_passkeys_with_where_each_is_known() {
        let (machines, people) = fleet();
        let directory = Directory::new(&machines, &people, "Firefox on Linux").unwrap();
        let you = You::new(&directory, &people);
        assert_eq!(you.roles(), "Owner of 2 machines");
        let keys: Vec<(String, usize, usize)> = you
            .passkeys
            .iter()
            .map(|p| (p.title(), p.machines.len(), p.only.len()))
            .collect();
        assert_eq!(
            keys,
            [
                ("Apple Passwords".to_owned(), 2, 1),
                ("1Password".to_owned(), 1, 0)
            ]
        );
        assert!(you.covered());
        assert_eq!(you.coverage(), "2 passkeys in 2 places, and 3 devices.");
        assert_eq!(
            you.summary(&you.passkeys[1]),
            "added Nov 11 · on 1 of 2 machines"
        );
        assert_eq!(
            you.after_removing(&you.passkeys[0]),
            "You'll still sign in with your 1Password passkey. studio knows you by this one \
             alone, so it keeps it until you add another there."
        );
        assert!(
            you.after_removing(&you.passkeys[1])
                .ends_with("Every machine forgets this one.")
        );
    }

    #[test]
    fn an_invite_link_reads_back_as_the_machines_it_was_made_of() {
        let minted = Minted {
            hosts: vec!["wss://devbox.example.com".into(), "10.0.0.2:7447".into()],
            fingerprint: "ab12".into(),
            invite: "t1".into(),
            name: "devbox".into(),
            expires_at: None,
        };
        let link = invite_link(&[minted], true, Some("Robin & co"), Some("Lina"));
        assert!(link.starts_with("herder://invite?by=Robin+%26+co&for=Lina&role=owner&host="));
        let Ok(Pasted::Invite(invite)) = paste::read(&link) else {
            panic!("not an invite: {link}")
        };
        assert!(invite.owner);
        assert_eq!(invite.by.as_deref(), Some("Robin & co"));
        assert_eq!(invite.machines[0].hosts.len(), 2);
        assert_eq!(invite.machines[0].invite, "t1");
    }

    #[test]
    fn codes_links_and_challenges_read_as_people_compare_them() {
        assert_eq!(halves("k7q-4pd"), "K7Q · 4PD");
        assert_eq!(expires_in(86_399), "in 24 hours");
        assert_eq!(expires_in(581), "in 9 min");
        assert_eq!(expires_in(-5), "now");
        assert_eq!(short_fingerprint(&"ab".repeat(32)), "abab abab … abab");
        assert_eq!(short("7Q2FbN8sHc1JdK9F9"), "7Q2F…K9F9");
        assert_eq!(
            browser_link("herder://browser?host=hub.example.com&code=MNPA-QRRW"),
            Some(("hub.example.com".into(), "MNPA-QRRW".into()))
        );
        assert_eq!(browser_link("herder://browser?code=x"), None);
        assert_eq!(list(&["a".into(), "b".into(), "c".into()]), "a, b and c");
        let challenge = |bytes: &[u8]| PasskeyChallenge {
            rp_id: "herder.sh".into(),
            challenge: URL_SAFE_NO_PAD.encode(bytes),
            expires_at: Timestamp::now(),
            allow_credentials: vec![],
        };
        let batched = batch(&[challenge(b"ab"), challenge(b"cd")]).unwrap();
        assert_eq!(batched.challenge, URL_SAFE_NO_PAD.encode(b"abcd"));
    }
}
