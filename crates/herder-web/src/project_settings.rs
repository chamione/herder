//! A project's settings, as the Mac app's `ProjectSettingsPage` and the Linux app's
//! (`linux/src/project_settings.rs`): its name, icon and background, the permissions, account
//! and setup command new sessions start with on each machine, where it is cloned and where it
//! could be, and removing it from a machine. What the page shows and sends is here, where unit
//! tests reach it; `project_settings_view` draws it.

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    CommandBody, HostId, MAX_PROJECT_ICON_BYTES, PROJECT_ICON_MEDIA_TYPES, Project, ProjectId,
    Role, SessionStatus,
};

/// The icon backgrounds to choose from; any other `#rrggbb` comes from the config file.
pub const BACKGROUNDS: [(&str, Option<&str>); 5] = [
    ("None", None),
    ("White", Some("#ffffff")),
    ("Light grey", Some("#e5e5e5")),
    ("Dark grey", Some("#2a2a2a")),
    ("Black", Some("#000000")),
];

/// A machine with the project: where its clones are and how many sessions it has there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clone {
    pub host_id: HostId,
    pub name: String,
    pub paths: Vec<String>,
    pub sessions: usize,
    /// Sessions that are not archived, which block removing the project from the machine.
    pub live: usize,
    pub owner: bool,
}

impl Clone {
    /// "1 session", "3 sessions".
    pub fn sessions_label(&self) -> String {
        if self.sessions == 1 {
            "1 session".to_owned()
        } else {
            format!("{} sessions", self.sessions)
        }
    }

    /// Why the project can't be removed from this machine now, if it can't.
    pub fn removal_blocked(&self) -> Option<String> {
        if !self.owner {
            return Some(format!("Only {}’s owners can remove it", self.name));
        }
        match self.live {
            0 => None,
            1 => Some("Archive its 1 live session first".to_owned()),
            n => Some(format!("Archive its {n} live sessions first")),
        }
    }
}

/// A machine without the project, which could clone it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub host_id: HostId,
    pub name: String,
    pub connected: bool,
    pub owner: bool,
}

impl Missing {
    /// What its row says: whether and how it could clone `remote`.
    pub fn detail(&self, remote: &str, cloning: bool) -> String {
        if cloning {
            format!("Cloning {remote}…")
        } else if !self.owner {
            "Not cloned · only its owners can clone it there".to_owned()
        } else if !self.connected {
            "Not cloned · connect to it to clone it there".to_owned()
        } else {
            format!("Not cloned · clones {remote} into its projects folder")
        }
    }
}

/// Where a project is, and where it could be cloned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    pub clones: Vec<Clone>,
    /// The `origin` remote of the project's first clone that has one.
    pub remote: Option<String>,
    pub missing: Vec<Missing>,
}

impl Reach {
    pub fn new(project_id: &ProjectId, machines: &[Machine]) -> Self {
        let clones = machines
            .iter()
            .filter_map(|machine| {
                let project = machine
                    .projects
                    .iter()
                    .find(|p| &p.project_id == project_id)?;
                let sessions: Vec<_> = machine
                    .sessions
                    .iter()
                    .filter(|s| s.project_id.as_ref() == Some(project_id))
                    .collect();
                Some(Clone {
                    host_id: machine.host_id.clone(),
                    name: machine.name.clone(),
                    paths: project.paths.clone(),
                    sessions: sessions.len(),
                    live: sessions
                        .iter()
                        .filter(|s| s.status != SessionStatus::Archived)
                        .count(),
                    owner: machine.role == Some(Role::Owner),
                })
            })
            .collect();
        let remote = machines
            .iter()
            .flat_map(|m| &m.projects)
            .find(|p| &p.project_id == project_id && p.remote.is_some())
            .and_then(|p| p.remote.clone());
        let missing = if remote.is_none() {
            Vec::new()
        } else {
            machines
                .iter()
                .filter(|m| {
                    m.hosts.is_empty()
                        && m.role.is_some()
                        && !m.projects.iter().any(|p| &p.project_id == project_id)
                })
                .map(|m| Missing {
                    host_id: m.host_id.clone(),
                    name: m.name.clone(),
                    connected: m.connection == ConnectionState::Connected,
                    owner: m.role == Some(Role::Owner),
                })
                .collect()
        };
        Self {
            clones,
            remote,
            missing,
        }
    }
}

/// "On 2 machines · github.com/acme/web".
pub fn status(project_id: &ProjectId, machines: usize) -> String {
    let count = if machines == 1 {
        "On 1 machine".to_owned()
    } else {
        format!("On {machines} machines")
    };
    format!("{count} · {}", project_id.as_str())
}

/// Who may change the shown machine's settings, when this browser may not: above the form.
pub fn owners_only(machine: &Machine) -> Option<String> {
    (machine.role != Some(Role::Owner))
        .then(|| format!("Only {}’s owners can change these settings", machine.name))
}

/// The name the machine gives the project when none is set: the last segment of its id.
pub fn default_name(project_id: &ProjectId) -> String {
    project_id
        .as_str()
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(project_id.as_str())
        .to_owned()
}

/// What the Icon row says of where the icon comes from.
pub fn icon_source(project: &Project) -> &'static str {
    if project.icon_uploaded {
        "Uploaded"
    } else if project.icon.is_none() {
        "None found in the clone"
    } else {
        "Found in the clone"
    }
}

/// Whether a file of `media_type` and `size` bytes can be a project's icon, and why not.
pub fn icon_problem(media_type: &str, size: usize) -> Option<String> {
    if !PROJECT_ICON_MEDIA_TYPES.contains(&media_type) {
        return Some("Pick a PNG, JPEG, SVG or ICO image.".to_owned());
    }
    (size > MAX_PROJECT_ICON_BYTES || size == 0).then(|| {
        format!(
            "Pick an image of at most {} KB.",
            MAX_PROJECT_ICON_BYTES / 1024
        )
    })
}

/// The machines whose projects the page changes together: each connected one this browser
/// owns that lists the project.
pub fn owned_with(project_id: &ProjectId, machines: &[Machine]) -> Vec<(HostId, Project)> {
    machines
        .iter()
        .filter(|m| m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected)
        .filter_map(|m| {
            let project = m.projects.iter().find(|p| &p.project_id == project_id)?;
            Some((m.host_id.clone(), project.clone()))
        })
        .collect()
}

/// `set_project_settings` for `project`, with its name and background as given.
pub fn settings_command(
    project: &Project,
    name: String,
    background: Option<String>,
) -> CommandBody {
    CommandBody::SetProjectSettings {
        project_id: project.project_id.clone(),
        name: Some(name),
        default_permission_mode: project.default_permission_mode,
        default_account: project.default_account.clone(),
        setup_command: project.setup_command.clone(),
        icon_background: background,
        private_artifacts: project.private_artifacts,
    }
}

/// The command that changes the appearance of `project` to `name` (blank goes back to the
/// repository's) and `background`, when that changes anything.
pub fn appearance(
    project: &Project,
    name: Option<&str>,
    background: Option<Option<String>>,
) -> Option<CommandBody> {
    let name = match name.map(str::trim) {
        Some("") => default_name(&project.project_id),
        Some(name) => name.to_owned(),
        None => project.name.clone(),
    };
    let background = background.unwrap_or_else(|| project.icon_background.clone());
    (name != project.name || background != project.icon_background)
        .then(|| settings_command(project, name, background))
}

/// The command that saves `changed` over `project`, when it differs.
pub fn new_sessions(project: &Project, changed: &Project) -> Option<CommandBody> {
    (changed != project).then(|| {
        settings_command(
            changed,
            changed.name.clone(),
            changed.icon_background.clone(),
        )
    })
}

#[cfg(test)]
mod tests {
    use herder_protocol::PermissionMode;

    use super::*;

    fn project() -> Project {
        serde_json::from_value(serde_json::json!({
            "project_id": "github.com/acme/web",
            "name": "web",
            "paths": ["/srv/web"],
            "remote": "git@github.com:acme/web.git",
        }))
        .expect("a project")
    }

    #[test]
    fn the_default_name_is_the_ids_last_segment() {
        assert_eq!(default_name(&ProjectId::new("github.com/acme/web")), "web");
        assert_eq!(default_name(&ProjectId::new("git@host:acme")), "acme");
        assert_eq!(
            status(&ProjectId::new("github.com/acme/web"), 2),
            "On 2 machines · github.com/acme/web"
        );
    }

    /// A blank name goes back to the repository's; an unchanged one sends nothing.
    #[test]
    fn renaming_sends_the_rest_of_the_settings_as_they_are() {
        let mut web = project();
        web.default_permission_mode = Some(PermissionMode::AutoEdit);
        assert_eq!(appearance(&web, Some(" web "), None), None);
        let Some(CommandBody::SetProjectSettings {
            name,
            default_permission_mode,
            icon_background,
            ..
        }) = appearance(&web, Some("Website"), Some(Some("#000000".to_owned())))
        else {
            panic!("a settings command");
        };
        assert_eq!(name.as_deref(), Some("Website"));
        assert_eq!(default_permission_mode, Some(PermissionMode::AutoEdit));
        assert_eq!(icon_background.as_deref(), Some("#000000"));
        web.name = "Website".to_owned();
        let Some(CommandBody::SetProjectSettings { name, .. }) = appearance(&web, Some(""), None)
        else {
            panic!("a settings command");
        };
        assert_eq!(name.as_deref(), Some("web"));
    }

    #[test]
    fn new_session_settings_send_only_a_change() {
        let web = project();
        assert_eq!(new_sessions(&web, &web), None);
        let mut changed = web.clone();
        changed.setup_command = Some("make setup".to_owned());
        let Some(CommandBody::SetProjectSettings { setup_command, .. }) =
            new_sessions(&web, &changed)
        else {
            panic!("a settings command");
        };
        assert_eq!(setup_command.as_deref(), Some("make setup"));
    }

    #[test]
    fn an_icon_is_an_image_of_a_known_type_under_the_limit() {
        assert_eq!(icon_problem("image/png", 1024), None);
        assert!(icon_problem("image/webp", 1024).is_some());
        assert!(icon_problem("image/png", MAX_PROJECT_ICON_BYTES + 1).is_some());
    }

    #[test]
    fn a_clone_with_live_sessions_cannot_be_removed() {
        let mut clone = Clone {
            host_id: HostId::new("studio"),
            name: "studio".to_owned(),
            paths: vec!["/srv/web".to_owned()],
            sessions: 2,
            live: 1,
            owner: true,
        };
        assert_eq!(
            clone.removal_blocked().as_deref(),
            Some("Archive its 1 live session first")
        );
        clone.live = 0;
        assert_eq!(clone.removal_blocked(), None);
        clone.owner = false;
        assert!(clone.removal_blocked().is_some());
        let missing = Missing {
            host_id: HostId::new("box"),
            name: "box".to_owned(),
            connected: false,
            owner: true,
        };
        assert_eq!(
            missing.detail("r", false),
            "Not cloned · connect to it to clone it there"
        );
    }
}
