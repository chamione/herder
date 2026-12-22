//! What starting a session picks, as the Linux app's `folders` and `skill_picker` do: a
//! machine's folders browsed through its daemon, git repositories first; and `$` skill
//! mentions in the prompt, which go in as `$name` and which the adapters rewrite for each
//! provider.

use std::collections::HashMap;

use herder_client_core::Machine;
use herder_protocol::{AccountId, DirectoryEntry, SessionId, SessionSkill, SkillSource};

/// A typed path as the folder to list and the start of a name in it.
pub fn split(typed: &str) -> (String, String) {
    if typed == "~" {
        return ("~".to_owned(), String::new());
    }
    if let Some(folder) = typed.strip_suffix('/') {
        let folder = if folder.is_empty() { "/" } else { folder };
        return (folder.to_owned(), String::new());
    }
    match typed.rfind('/') {
        None => (typed.to_owned(), String::new()),
        Some(0) => ("/".to_owned(), typed[1..].to_owned()),
        Some(at) => (typed[..at].to_owned(), typed[at + 1..].to_owned()),
    }
}

/// The folder above `path`.
pub fn parent(path: &str) -> String {
    let trimmed = if path.len() > 1 {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    match trimmed.rfind('/') {
        None | Some(0) => "/".to_owned(),
        Some(at) => trimmed[..at].to_owned(),
    }
}

/// `name` in the folder `base`.
pub fn join(base: &str, name: &str) -> String {
    if base.ends_with('/') {
        format!("{base}{name}")
    } else {
        format!("{base}/{name}")
    }
}

/// The folders of a listing whose name starts with `start`, any case: repositories first,
/// each by name.
pub fn folders(entries: &[DirectoryEntry], start: &str) -> Vec<DirectoryEntry> {
    let start = start.to_lowercase();
    let mut folders: Vec<DirectoryEntry> = entries
        .iter()
        .filter(|e| e.is_dir && e.name.to_lowercase().starts_with(&start))
        .cloned()
        .collect();
    folders.sort_by_key(|e| (!e.is_repo, e.name.to_lowercase()));
    folders
}

/// Whether `path` names a folder a machine can take as a project: absolute, or in its home.
pub fn is_path(path: &str) -> bool {
    let path = path.trim();
    path.starts_with('/') || path.starts_with("~/")
}

/// The skill name being typed at the end of `text`: what follows the `$` that starts its last
/// word; `None` when that word is no mention.
pub fn query(text: &str) -> Option<&str> {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or(text);
    let name = word.strip_prefix('$')?;
    name.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        .then_some(name)
}

/// The skills `query` picks: those whose name starts with it, then those that hold it, each
/// by name.
pub fn matches(query: &str, skills: &[SessionSkill]) -> Vec<SessionSkill> {
    let mut named = unique(skills);
    named.sort_by(|a, b| a.name.cmp(&b.name));
    if query.is_empty() {
        return named;
    }
    let (starting, rest): (Vec<_>, Vec<_>) = named
        .into_iter()
        .filter(|skill| skill.name.contains(query))
        .partition(|skill| skill.name.starts_with(query));
    starting.into_iter().chain(rest).collect()
}

/// `text` with the mention being typed at its end completed to `name`, and a space after.
pub fn complete(text: &str, name: &str) -> String {
    match query(text) {
        Some(typed) => format!("{}${name} ", &text[..text.len() - typed.len() - 1]),
        None => text.to_owned(),
    }
}

/// One skill per name: a project skill of the same name as a library one is the one the agent
/// gets, as its CLI prefers it.
fn unique(skills: &[SessionSkill]) -> Vec<SessionSkill> {
    let mut by_name: HashMap<&str, &SessionSkill> = HashMap::new();
    for skill in skills {
        if by_name
            .get(skill.name.as_str())
            .is_none_or(|kept| kept.source != SkillSource::Project)
        {
            by_name.insert(&skill.name, skill);
        }
    }
    by_name.into_values().cloned().collect()
}

/// Where a skill comes from, as the picker says it.
pub fn source(skill: &SessionSkill) -> &'static str {
    match skill.source {
        SkillSource::Library => "Library",
        SkillSource::Project => "Project",
        SkillSource::Account => "Account",
    }
}

/// The skills a session's agent may use, as its machine lists them.
pub fn of_session(machine: &Machine, session_id: &SessionId) -> Vec<SessionSkill> {
    machine
        .session_skills
        .get(session_id)
        .cloned()
        .unwrap_or_default()
}

/// The skills a new session on `machine` gets: the library skills enabled there, and those in
/// the config dir of `account`, the account it starts on.
pub fn for_draft(machine: &Machine, account: Option<&AccountId>) -> Vec<SessionSkill> {
    let Some(status) = &machine.skills else {
        return Vec::new();
    };
    let library = status
        .skills
        .iter()
        .filter(|skill| skill.enabled)
        .map(|skill| SessionSkill {
            name: skill.name.clone(),
            description: skill.description.clone(),
            source: SkillSource::Library,
            path: None,
        });
    let own = status
        .accounts
        .iter()
        .find(|a| Some(&a.account_id) == account)
        .map(|a| a.skills.clone())
        .unwrap_or_default();
    library.chain(own).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, is_repo: bool) -> DirectoryEntry {
        DirectoryEntry {
            name: name.to_owned(),
            is_dir,
            is_repo,
        }
    }

    fn skill(name: &str, source: SkillSource) -> SessionSkill {
        SessionSkill {
            name: name.to_owned(),
            description: String::new(),
            source,
            path: None,
        }
    }

    #[test]
    fn a_typed_path_browses_its_folder_for_names_starting_as_typed() {
        assert_eq!(split("~"), ("~".to_owned(), String::new()));
        assert_eq!(split("/srv/"), ("/srv".to_owned(), String::new()));
        assert_eq!(split("/srv/we"), ("/srv".to_owned(), "we".to_owned()));
        assert_eq!(split("/sr"), ("/".to_owned(), "sr".to_owned()));
        assert_eq!(parent("/srv/web/"), "/srv");
        assert_eq!(parent("/srv"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(join("/", "srv"), "/srv");
        assert_eq!(join("/srv", "web"), "/srv/web");
        assert!(is_path("~/code") && is_path(" /srv") && !is_path("code"));
    }

    #[test]
    fn repositories_come_first_then_folders_by_name_and_files_never() {
        let entries = [
            entry("notes.txt", false, false),
            entry("Zeta", true, true),
            entry("alpha", true, false),
            entry("web", true, true),
            entry("work", true, false),
        ];
        let names = |start| -> Vec<String> {
            folders(&entries, start)
                .into_iter()
                .map(|e| e.name)
                .collect()
        };
        assert_eq!(names(""), ["web", "Zeta", "alpha", "work"]);
        assert_eq!(names("W"), ["web", "work"]);
    }

    #[test]
    fn a_mention_picks_skills_by_name_and_completes_to_the_chosen_one() {
        let skills = [
            skill("review", SkillSource::Library),
            skill("pre-review", SkillSource::Account),
            skill("deploy", SkillSource::Library),
            skill("review", SkillSource::Project),
        ];
        assert_eq!(query("Please $rev"), Some("rev"));
        assert_eq!(query("$"), Some(""));
        assert_eq!(query("Costs $5.00 now"), None);
        assert_eq!(query("$Rev"), None);
        let picked = matches("rev", &skills);
        let names: Vec<(&str, &str)> = picked.iter().map(|s| (&*s.name, source(s))).collect();
        assert_eq!(names, [("review", "Project"), ("pre-review", "Account")]);
        assert_eq!(matches("", &skills).len(), 3);
        assert_eq!(complete("Please $rev", "review"), "Please $review ");
        assert_eq!(complete("No mention", "review"), "No mention");
    }
}
