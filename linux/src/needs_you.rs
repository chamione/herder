//! What Hub asks of you, as the Mac app's `HubProblem`: problems, each a callout at the top of
//! Hub with the one button that deals with it, counted in Hub's header; and updates, a row
//! each under the machines, counted nowhere. Then your devices.

use std::rc::Rc;

use adw::prelude::*;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{HostId, HostNeed, Role};

use crate::design::{self, DestructiveAction, Kind, Scope, Tone};
use crate::directory::{self, Directory, list};
use crate::provider_versions::{self, is_newer, provider_name};
use crate::remote::Reach;

/// What a problem's button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Show the code a new device of yours scans: Add › A device of yours.
    AddDevice,
    /// Update herder on these machines when they are idle.
    UpdateHerder(Vec<HostId>),
    /// Update every CLI herder can update.
    UpdateClis,
    /// Sign the account in again on its machine.
    SignIn { host_id: HostId },
    /// Ask a Mac to install Apple's developer tools: Apple's installer shows there.
    InstallDeveloperTools { host_id: HostId },
    /// Nothing to press here: the problem's line says what to do on the machine.
    OnTheMachine,
    /// Remove the machine's own accounts its hub already provides, once confirmed
    /// ([`using_hub`]): `machine` is its name, `names` the accounts', `count` how many.
    UseHubAccounts {
        host_id: HostId,
        machine: String,
        names: String,
        count: usize,
    },
    /// Import the config the router's VPN gives this device, from a file or its text
    /// ([`crate::remote_page::import_wireguard`]); herder's own VPN on `hub` is the card's
    /// second button.
    ImportRouterVpn { hub: HostId },
    /// Set herder's VPN up on this hub ([`crate::remote_page::setup`]).
    SetUpRemoteAccess { hub: HostId },
}

/// Something on your machines with the one button that deals with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub id: String,
    /// An update, which stops nothing.
    pub suggestion: bool,
    pub icon: &'static str,
    pub title: String,
    pub detail: String,
    pub action: String,
    pub fix: Fix,
}

/// The connected machines you own that run sessions on a herder older than the newest one:
/// the `latest` release when known, else the newest of theirs; with that newest.
pub fn behind<'a>(machines: &'a [Machine], latest: Option<&str>) -> Vec<(&'a Machine, String)> {
    let owned: Vec<&Machine> = machines
        .iter()
        .filter(|m| {
            m.role == Some(Role::Owner)
                && m.hosts.is_empty()
                && m.connection == ConnectionState::Connected
        })
        .collect();
    let Some(newest) = owned
        .iter()
        .filter_map(|m| m.herder_version.clone())
        .chain(latest.map(str::to_owned))
        .reduce(|a, b| if is_newer(&b, &a) { b } else { a })
    else {
        return Vec::new();
    };
    owned
        .into_iter()
        .filter(|m| {
            m.herder_version
                .as_deref()
                .is_none_or(|version| is_newer(&newest, version))
        })
        .map(|m| (m, newest.clone()))
        .collect()
}

/// "trash-can-01 has 3 accounts your hub already provides".
pub fn provided_title(machine: &str, count: usize) -> String {
    let accounts = if count == 1 {
        "1 account".to_owned()
    } else {
        format!("{count} accounts")
    };
    format!("{machine} has {accounts} your hub already provides")
}

/// What names the hub's own proxy among the accounts the hub provides: never its label.
const HUB_PROXY: &str = "Hub proxy";

/// What removing `machine`'s `count` accounts its hub already provides, `names`, asks first:
/// they leave this machine alone, sessions keep running, and each CLI's own login stays.
pub fn using_hub(machine: &str, names: &str, count: usize) -> DestructiveAction {
    DestructiveAction {
        verb: "Remove".to_owned(),
        object: if count == 1 {
            "machine’s account the hub provides".to_owned()
        } else {
            format!("machine’s {count} accounts the hub provides")
        },
        identity: names.to_owned(),
        detail: String::new(),
        scope: Scope::Machine(machine.to_owned()),
        preposition: "from".to_owned(),
        consequences: names
            .split(", ")
            .any(|name| name == HUB_PROXY)
            .then(|| {
                "Hub proxy is replaced by Hub, the same proxy with nothing to set up.".to_owned()
            })
            .into_iter()
            .chain([
                format!(
                    "New sessions and projects on {machine} use Hub instead, which picks one of \
                     the hub’s logins with room."
                ),
                "Running sessions keep going; their next turn moves to Hub or the hub login of \
                 the same email."
                    .to_owned(),
                "Other machines and the hub are not changed.".to_owned(),
            ])
            .collect(),
        recovery: Some(format!(
            "Each CLI’s own login stays on {machine}’s disk; herder never reads or deletes it, \
             so adding it again is instant."
        )),
        irreversible: None,
    }
}

/// Everything to deal with across `machines`, problems first, then suggestions: a device of
/// yours missing from a machine you own, what a machine lacks to get projects, a signed-out
/// account, accounts its hub provides already, then herder and CLI updates.
/// `latest` is the newest herder release, when known.
pub fn found(
    machines: &[Machine],
    directory: Option<&Directory>,
    latest: Option<&str>,
) -> Vec<Problem> {
    let mut found = Vec::new();
    if let Some(directory) = directory {
        found.extend(missing_devices(directory));
    }
    for machine in machines.iter().filter(|m| m.role == Some(Role::Owner)) {
        // A hub runs no sessions, so gets no projects.
        if machine.hosts.is_empty() {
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
                icon: "avatar-default-symbolic",
                title: format!(
                    "{} · {who} is signed out on {}",
                    provider_name(&account.provider),
                    machine.name
                ),
                detail: "Sessions there can’t use it until it signs in again.".to_owned(),
                action: "Sign in…".to_owned(),
                fix: Fix::SignIn {
                    host_id: machine.host_id.clone(),
                },
            });
        }
        let provided: Vec<String> = machine
            .accounts
            .iter()
            .filter(|a| a.provided_by_hub.is_some())
            .map(|a| match (&a.email, &a.endpoint) {
                (Some(email), _) => email.clone(),
                // An endpoint the hub provides is the hub's own proxy.
                (None, Some(_)) => HUB_PROXY.to_owned(),
                (None, None) => a.label.clone(),
            })
            .collect();
        if !provided.is_empty() {
            let count = provided.len();
            found.push(Problem {
                id: format!("provided-by-hub.{}", machine.host_id),
                suggestion: false,
                icon: "avatar-default-symbolic",
                title: provided_title(&machine.name, count),
                detail: provided.join(", "),
                action: "Use the hub’s…".to_owned(),
                fix: Fix::UseHubAccounts {
                    host_id: machine.host_id.clone(),
                    machine: machine.name.clone(),
                    names: provided.join(", "),
                    count,
                },
            });
        }
    }
    let behind: Vec<(&Machine, String)> = behind(machines, latest)
        .into_iter()
        .filter(|(m, _)| m.herder_version.is_some())
        .collect();
    if let Some((_, newest)) = behind.first() {
        let mut versions: Vec<&str> = behind
            .iter()
            .filter_map(|(m, _)| m.herder_version.as_deref())
            .collect();
        versions.sort_unstable();
        versions.dedup();
        let names = list(
            &behind
                .iter()
                .map(|(m, _)| m.name.clone())
                .collect::<Vec<_>>(),
        );
        let run = if behind.len() == 1 { "runs" } else { "run" };
        found.push(Problem {
            id: "herder-update".to_owned(),
            suggestion: true,
            icon: "go-up-symbolic",
            title: format!("herder {newest} is out"),
            detail: match versions.as_slice() {
                [one] => format!("{names} {run} {one}."),
                _ => format!("{names} {run} an older herder."),
            },
            action: if behind.len() == 1 {
                "Update".to_owned()
            } else {
                format!("Update all {}", behind.len())
            },
            fix: Fix::UpdateHerder(behind.iter().map(|(m, _)| m.host_id.clone()).collect()),
        });
    }
    let clis = provider_versions::updatable(machines);
    if !clis.is_empty() {
        let mut providers: Vec<String> = clis.iter().map(|c| provider_name(&c.provider)).collect();
        providers.sort();
        providers.dedup();
        let mut hosts: Vec<String> = clis.iter().map(|c| c.machine.clone()).collect();
        hosts.sort();
        hosts.dedup();
        let has = if clis.len() == 1 {
            "has an update"
        } else if providers.len() == 1 {
            "has updates"
        } else {
            "have updates"
        };
        found.push(Problem {
            id: "cli-updates".to_owned(),
            suggestion: true,
            icon: "folder-download-symbolic",
            title: format!("{} {has}", list(&providers)),
            detail: format!("On {}.", list(&hosts)),
            action: if clis.len() == 1 {
                "Update"
            } else {
                "Update all"
            }
            .to_owned(),
            fix: Fix::UpdateClis,
        });
    }
    found
}

/// What `machine` lacks to get a project's code, as the Mac app's machine page says it, with
/// Install for Apple's developer tools.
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
            Fix::OnTheMachine,
        ),
        HostNeed::Github => (
            format!("{name} can’t reach GitHub with SSH"),
            format!(
                "Public projects still clone over HTTPS. For a private one, run gh auth login on \
                 {name}, or add its SSH key to GitHub."
            ),
            "",
            Fix::OnTheMachine,
        ),
    };
    Problem {
        id: format!("needs.{}/{need:?}", machine.host_id),
        suggestion: false,
        icon: "dialog-warning-symbolic",
        title,
        detail,
        action: action.to_owned(),
        fix,
    }
}

/// Your other devices that are not signed in to every machine you own. A terminal signs in to
/// one machine with `herder login`, so it misses none.
pub fn missing_devices(directory: &Directory) -> Vec<Problem> {
    let owned: Vec<&directory::Column> = directory
        .columns
        .iter()
        .filter(|c| !c.hub && directory.me.roles.get(&c.id) == Some(&Role::Owner))
        .collect();
    directory
        .devices
        .iter()
        .filter(|d| !d.current && d.kind != directory::Kind::Terminal)
        .filter_map(|device| {
            let missing: Vec<String> = owned
                .iter()
                .filter(|c| !device.paired.contains_key(&c.id))
                .map(|c| c.name.clone())
                .collect();
            (!missing.is_empty()).then(|| Problem {
                id: format!("device.{}", device.id),
                suggestion: false,
                icon: device.icon(),
                title: format!("Your {} isn’t on {} yet", device.title(), list(&missing)),
                detail: format!(
                    "Show the code here, and scan it on your {} to sign in to the rest.",
                    device.title()
                ),
                action: "Show Code".to_owned(),
                fix: Fix::AddDevice,
            })
        })
        .collect()
}

/// The owner's machines work only at home ([`Reach::only_at_home`]): File or text… imports the
/// config the router's VPN gives this device; herder's own VPN on the hub is the second way.
pub fn only_at_home(reach: &Reach) -> Option<Problem> {
    let hub = reach.hub.host_id.clone().filter(|_| reach.only_at_home())?;
    Some(Problem {
        id: "only-at-home".to_owned(),
        suggestion: false,
        icon: "go-home-symbolic",
        title: "Your machines work only at home".to_owned(),
        detail: "Away from home, herder connects through your router’s VPN. Import the config \
                 your router gives this device."
            .to_owned(),
        action: "File or text…".to_owned(),
        fix: Fix::ImportRouterVpn { hub },
    })
}

/// Hub's header line: "2 need you", or "Everything is set up" with nothing to fix.
pub fn status(problems: &[Problem]) -> String {
    match problems.iter().filter(|p| !p.suggestion).count() {
        0 => "Everything is set up".to_owned(),
        1 => "1 needs you".to_owned(),
        n => format!("{n} need you"),
    }
}

/// The top of Hub: each thing that needs you as a callout, with the button that fixes it.
// screen: needs-you
pub fn section(problems: &[Problem], fix: &Rc<dyn Fn(&Fix)>) -> adw::PreferencesGroup {
    let group = design::group("Needs you", None);
    for problem in problems {
        let button = design::button(&problem.action, Kind::Secondary);
        let (fixing, wanted) = (Rc::clone(fix), problem.fix.clone());
        button.connect_clicked(move |_| fixing(&wanted));
        let mut buttons = if problem.fix == Fix::OnTheMachine {
            Vec::new()
        } else {
            vec![button]
        };
        // The router's VPN first; herder's own VPN on the hub is the other way.
        if let Fix::ImportRouterVpn { hub } = &problem.fix {
            let own = design::button("Or run herder’s own VPN on the hub…", Kind::Ghost);
            let (fix, wanted) = (Rc::clone(fix), Fix::SetUpRemoteAccess { hub: hub.clone() });
            own.connect_clicked(move |_| fix(&wanted));
            buttons.push(own);
        }
        group.add(&design::callout(
            Tone::Warning,
            &problem.title,
            &problem.detail,
            &buttons,
        ));
    }
    group
}

/// The updates that are out, a row each with its button: a newer herder, newer provider
/// CLIs. Nothing here needs you.
// screen: updates
pub fn updates(updates: &[Problem], fix: &Rc<dyn Fn(&Fix)>) -> adw::PreferencesGroup {
    let group = design::group("Updates", None);
    for update in updates {
        let button = design::button(&update.action, Kind::Secondary);
        let (fix, wanted) = (Rc::clone(fix), update.fix.clone());
        button.connect_clicked(move |_| fix(&wanted));
        group.add(&design::data_row(
            &update.title,
            &update.detail,
            &design::mark(Some(update.icon), ""),
            &[button.upcast()],
            false,
        ));
    }
    group
}

/// Your devices: a row per Mac, iPhone, Linux app and terminal signed in as you, this one
/// marked, each with how many machines it is on.
// screen: devices
pub fn devices(directory: &Directory) -> adw::PreferencesGroup {
    let group = design::group("Your devices", None);
    for device in &directory.devices {
        let mut suffixes = Vec::new();
        if device.current {
            suffixes.push(design::badge("This device", None, Tone::Neutral).upcast());
        }
        group.add(&design::data_row(
            device.name(),
            &device.summary(),
            &design::mark(Some(device.icon()), ""),
            &suffixes,
            false,
        ));
    }
    group
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::directory::{Column, Device, Person};
    use crate::lists::tests::machine;

    #[test]
    fn an_older_herder_and_a_device_missing_from_a_machine_are_found() {
        let mut a = machine("a", "trash-can-01", Vec::new());
        a.herder_version = Some("0.20.0".to_owned());
        let mut b = machine("b", "work-mbp", Vec::new());
        b.herder_version = Some("0.21.0".to_owned());
        let directory = Directory {
            columns: vec![
                Column {
                    id: HostId::new("a"),
                    name: "trash-can-01".to_owned(),
                    hub: false,
                },
                Column {
                    id: HostId::new("b"),
                    name: "work-mbp".to_owned(),
                    hub: false,
                },
            ],
            me: Person {
                id: "me".to_owned(),
                name: "Tomas".to_owned(),
                roles: BTreeMap::from([
                    (HostId::new("a"), Role::Owner),
                    (HostId::new("b"), Role::Owner),
                ]),
            },
            devices: vec![Device {
                id: "herder-ios".to_owned(),
                kind: crate::directory::Kind::Phone,
                last_seen: None,
                current: false,
                paired: BTreeMap::from([(HostId::new("b"), vec!["d1".to_owned()])]),
            }],
            teammates: Vec::new(),
        };
        let problems = found(&[a, b], Some(&directory), None);
        let said: Vec<(&str, &str, &str)> = problems
            .iter()
            .map(|p| (p.title.as_str(), p.detail.as_str(), p.action.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                (
                    "Your iPhone isn’t on trash-can-01 yet",
                    "Show the code here, and scan it on your iPhone to sign in to the rest.",
                    "Show Code"
                ),
                (
                    "herder 0.21.0 is out",
                    "trash-can-01 runs 0.20.0.",
                    "Update"
                ),
            ]
        );
        assert_eq!(status(&problems), "1 needs you");
    }

    #[test]
    fn what_a_machine_lacks_to_get_projects_needs_you() {
        let mut air = machine("a", "MacBookAir", Vec::new());
        air.needs = vec![HostNeed::DeveloperTools, HostNeed::Github];
        let problems = found(&[air], None, None);
        let said: Vec<(&str, &str, &Fix)> = problems
            .iter()
            .map(|p| (p.title.as_str(), p.action.as_str(), &p.fix))
            .collect();
        assert_eq!(
            said,
            [
                (
                    "MacBookAir needs Apple’s developer tools to get projects",
                    "Install",
                    &Fix::InstallDeveloperTools {
                        host_id: HostId::new("a")
                    }
                ),
                (
                    "MacBookAir can’t reach GitHub with SSH",
                    "",
                    &Fix::OnTheMachine
                ),
            ]
        );
        assert_eq!(status(&problems), "2 need you");
    }

    #[test]
    fn a_machines_accounts_its_hub_provides_are_one_problem() {
        let account = |id: &str, email: Option<&str>, endpoint: Option<&str>, by: Option<&str>| {
            serde_json::from_value::<herder_protocol::Account>(serde_json::json!({
                "account_id": id, "provider": "claude", "label": "Vault", "usage": [],
                "email": email, "endpoint": endpoint, "provided_by_hub": by,
            }))
            .expect("an account")
        };
        let mut a = machine("a", "trash-can-01", Vec::new());
        a.accounts = vec![
            account(
                "claude-main",
                Some("ada@example.com"),
                None,
                Some("vault-ada"),
            ),
            account(
                "vault",
                None,
                Some("http://172.20.40.200:8317"),
                Some("hub-claude"),
            ),
            account(
                "vault-ada",
                Some("ada@example.com"),
                Some("http://127.0.0.1:1"),
                None,
            ),
        ];
        let problems = found(&[a], None, None);
        let [problem] = problems.as_slice() else {
            panic!("expected one problem, got {problems:?}");
        };
        assert_eq!(
            problem.title,
            "trash-can-01 has 2 accounts your hub already provides"
        );
        // The word Vault is never shown: the hub's proxy is the Hub proxy.
        assert_eq!(problem.detail, "ada@example.com, Hub proxy");
        assert_eq!(problem.action, "Use the hub’s…");
        let Fix::UseHubAccounts {
            machine,
            names,
            count,
            ..
        } = &problem.fix
        else {
            panic!("expected Use the hub’s, got {:?}", problem.fix);
        };
        let removal = using_hub(machine, names, *count);
        assert_eq!(
            removal.title(),
            "Remove this machine’s 2 accounts the hub provides?"
        );
        assert_eq!(removal.confirm_title(), "Remove from trash-can-01");
        assert!(!removal.needs_typing());
        assert!(removal.recovery.unwrap().contains("trash-can-01’s disk"));
        // The proxy is replaced by Hub, and says so.
        assert_eq!(
            removal.consequences[0],
            "Hub proxy is replaced by Hub, the same proxy with nothing to set up."
        );
        let logins = using_hub(machine, "ada@example.com", 1);
        assert!(logins.consequences[0].starts_with("New sessions"));
    }

    #[test]
    fn a_newer_release_names_every_machine_behind_it() {
        let mut a = machine("a", "trash-can-01", Vec::new());
        a.herder_version = Some("0.28.4".to_owned());
        let mut b = machine("b", "work-mbp", Vec::new());
        b.herder_version = Some("0.28.4".to_owned());
        let problems = found(&[a, b], None, Some("0.29.1"));
        let update = problems
            .iter()
            .find(|p| p.id == "herder-update")
            .map(|p| (p.title.as_str(), p.detail.as_str(), p.action.as_str()));
        assert_eq!(
            update,
            Some((
                "herder 0.29.1 is out",
                "trash-can-01 and work-mbp run 0.28.4.",
                "Update all 2"
            ))
        );
    }
}
