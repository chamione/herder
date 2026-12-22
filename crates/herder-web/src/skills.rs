//! Skills, as the Mac app's (`SkillsView.swift`) and the Linux app's (`linux/src/skills.rs`):
//! three tabs. **Library**: every skill with the providers it reaches and its switch: one for
//! every machine on the hub's library, and one per machine that keeps its own. **Accounts**: the
//! skills in each account's own folder. **Projects**: the skills checked in to a project.
//! Owners add, import, edit and delete skills; members only look. What the page shows and
//! writes is here, where unit tests reach it; `skills_view` draws it.

use std::collections::{BTreeMap, HashMap};

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    Bytes, HostId, ProjectId, Provider, Role, SessionSkill, SkillFile, SkillSource,
};

/// The Skills page's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Library,
    Account,
    Project,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Library, Tab::Account, Tab::Project];

    pub fn name(self) -> &'static str {
        match self {
            Tab::Library => "library",
            Tab::Account => "account",
            Tab::Project => "project",
        }
    }

    pub fn title(self) -> &'static str {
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
    /// Whether the person may change the library through this machine now.
    pub fn writable(&self) -> bool {
        self.connected && self.owner && self.reported
    }

    /// Why the person can't change the library through this machine; `None` when they can.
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
    /// Whether the person may turn it on or off there now.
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

    /// Whether the library has a skill named `name`.
    pub fn has(&self, name: &str) -> bool {
        self.skills.iter().any(|skill| skill.name == name)
    }

    /// The machine a change of the hub's library goes through: the first the person can write
    /// to.
    pub fn hub_writer(&self) -> Option<&HostId> {
        self.checkouts
            .iter()
            .find(|c| c.hub && c.writable())
            .map(|c| &c.host_id)
    }

    /// The machine a write goes through: the hub's library's writer, else the first machine
    /// the person can write to.
    pub fn writer(&self) -> Option<&HostId> {
        self.hub_writer().or_else(|| {
            self.checkouts
                .iter()
                .find(|c| c.writable())
                .map(|c| &c.host_id)
        })
    }

    /// The machines a write goes to: one for the hub's library, which the hub gives the rest,
    /// then every machine with a library of its own the person can write to.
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

    /// Where a change of a skill lands: "every machine" when it reaches all of them, else the
    /// ones it reaches.
    pub fn scope(&self) -> String {
        let names = self.reach();
        if names.len() > 1 && names.len() == self.checkouts.len() {
            "every machine".to_owned()
        } else {
            join_names(&names)
        }
    }

    /// Writing over or deleting the skill `name`: `verb` it, with `consequences`.
    pub fn destructive(&self, verb: &str, name: &str, mut consequences: Vec<String>) -> Change {
        let delete = verb == "Delete";
        if delete && self.hub_writer().is_some() {
            consequences.push("Every machine linked to your hub loses the skill.".to_owned());
        }
        let preposition = if delete { "from" } else { "on" };
        Change {
            title: format!("{verb} {name}?"),
            verb: verb.to_owned(),
            scope: format!("{verb}s the skill {preposition} {}.", self.scope()),
            consequences,
            irreversible: if delete {
                "Its instructions and files are gone. To use it again, you have to write it again."
            } else {
                "Its current instructions and files are gone. To use them again, you have to \
                 write them again."
            }
            .to_owned(),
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

/// A change that loses something for good, as its confirmation states it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub title: String,
    /// Its button.
    pub verb: String,
    /// Where it lands.
    pub scope: String,
    pub consequences: Vec<String>,
    /// What can't be undone.
    pub irreversible: String,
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

/// Most characters a skill name may have, as the protocol allows.
const MAX_NAME: usize = 64;

/// Names as a sentence lists them: "studio", "studio and laptop", "a, b and c".
pub fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Whether `name` may name a skill, as the daemon checks it: lowercase ASCII letters, digits
/// and hyphens, neither starting nor ending with a hyphen nor holding two in a row.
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

/// A folder the person picked for an import, as the browser gives it: the folder's name and
/// its files, as `put_skill` takes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub name: String,
    pub files: Vec<SkillFile>,
}

/// The skill folder the browser gave as `picked`: each file by its path from the folder the
/// person picked, `folder/scripts/run.sh`, with its bytes. Every file but the hidden ones,
/// with paths relative to the folder, which has a `SKILL.md` at its top. A browser can't tell
/// whether a file is executable, so none is.
pub fn folder_files(picked: Vec<(String, Vec<u8>)>) -> Result<Folder, String> {
    let mut name = None;
    let mut files = Vec::new();
    for (path, data) in picked {
        let Some((top, relative)) = path.split_once('/') else {
            continue;
        };
        name.get_or_insert_with(|| top.to_owned());
        if relative.split('/').any(|part| part.starts_with('.')) {
            continue;
        }
        files.push(SkillFile {
            path: relative.to_owned(),
            data: Bytes(data),
            executable: false,
        });
    }
    let name = name.ok_or("The folder is empty.")?;
    if !files.iter().any(|file| file.path == "SKILL.md") {
        return Err(format!("{name} has no SKILL.md at its top."));
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Folder { name, files })
}

pub fn provider_name(provider: &Provider) -> String {
    herder_client_core::catalog_entry(provider).map_or_else(
        || provider.as_str().to_owned(),
        |e| e.display_name.to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(id: &str, connected: bool, hub: bool) -> Checkout {
        Checkout {
            host_id: HostId::new(id),
            name: id.to_owned(),
            connected,
            owner: true,
            reported: true,
            hub,
        }
    }

    #[test]
    fn a_machine_the_person_cannot_change_says_why() {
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
    fn the_hubs_library_is_written_through_one_machine_and_reaches_every_one() {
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
        assert_eq!(library.scope(), "every machine");
        let delete = library.destructive("Delete", "deploy", Vec::new());
        assert_eq!(
            delete.consequences,
            ["Every machine linked to your hub loses the skill."]
        );
        assert_eq!(delete.scope, "Deletes the skill from every machine.");

        let own = Library {
            checkouts: vec![
                checkout("devbox", true, false),
                checkout("pi", false, false),
            ],
            skills: Vec::new(),
        };
        assert!(!own.hub());
        assert_eq!(own.writers(), [HostId::new("devbox")]);
        let replace = own.destructive("Replace", "deploy", Vec::new());
        assert!(replace.consequences.is_empty());
        assert_eq!(replace.scope, "Replaces the skill on devbox.");
        assert!(replace.irreversible.starts_with("Its current instructions"));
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
    fn a_picked_folder_is_read_without_its_hidden_files() {
        let picked = vec![
            (
                "Review PR/scripts/run.sh".to_owned(),
                b"#!/bin/sh\n".to_vec(),
            ),
            ("Review PR/SKILL.md".to_owned(), b"---\n".to_vec()),
            ("Review PR/.git/HEAD".to_owned(), b"x".to_vec()),
            ("Review PR/.hidden".to_owned(), b"x".to_vec()),
        ];
        let folder = folder_files(picked).unwrap();
        assert_eq!(folder.name, "Review PR");
        let paths: Vec<&str> = folder.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["SKILL.md", "scripts/run.sh"]);
        let none = folder_files(vec![("notes/README.md".to_owned(), Vec::new())]);
        assert_eq!(none.unwrap_err(), "notes has no SKILL.md at its top.");
        assert_eq!(
            folder_files(Vec::new()).unwrap_err(),
            "The folder is empty."
        );
    }
}
