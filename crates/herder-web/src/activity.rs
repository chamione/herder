//! Activity, as the Mac app's `ActivityPanel`: the jobs this browser started on its machines,
//! kept while the page is open — the provider logins it runs to add or sign in an account,
//! and the installs and updates of a provider's CLI. A login waits on the person until it
//! ends; each stays listed until cleared once it has ended. How a job reads is here, where unit
//! tests reach it; `activity_view` draws it.

/// Where a job's terminal stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    /// Its terminal closed, with the exit code when the machine gave one.
    Ended(Option<i32>),
    /// It never started, with why.
    Failed(String),
}

/// What a job runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// A provider login, adding an account or signing one in again; it waits on the person.
    Login {
        /// Whether it adds an account, which is done only once the machine lists it.
        adds: bool,
    },
    /// Installing or updating a provider's CLI.
    Install,
}

/// The group a job is listed under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    NeedsYou,
    Running,
    Done,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Running => "Running",
            Self::Done => "Done",
        }
    }
}

/// How a job stands, in its group, with a line and whether it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub group: Group,
    pub text: String,
    pub failed: bool,
}

/// How a `job` at `phase` stands; `added` is whether the machine lists the account a login
/// adds.
pub fn standing(job: Job, phase: &Phase, added: bool) -> Standing {
    let done = |text: &str| Standing {
        group: Group::Done,
        text: text.to_owned(),
        failed: false,
    };
    let failed = |text: String| Standing {
        group: Group::Done,
        text,
        failed: true,
    };
    if added {
        return done("Signed in");
    }
    match (job, phase) {
        (Job::Login { .. }, Phase::Starting | Phase::Running) => Standing {
            group: Group::NeedsYou,
            text: "Waiting for you to sign in".to_owned(),
            failed: false,
        },
        (Job::Install, Phase::Starting) => Standing {
            group: Group::Running,
            text: "Starting".to_owned(),
            failed: false,
        },
        (Job::Install, Phase::Running) => Standing {
            group: Group::Running,
            text: "Installing".to_owned(),
            failed: false,
        },
        (Job::Login { adds: true }, Phase::Ended(Some(0))) => {
            failed("Ended without adding the account".to_owned())
        }
        (_, Phase::Ended(Some(0))) => done("Done"),
        (_, Phase::Ended(Some(code))) => failed(format!("Exited with {code}")),
        (_, Phase::Ended(None)) => failed("Ended".to_owned()),
        (_, Phase::Failed(why)) => failed(why.clone()),
    }
}

/// What the Activity row sums up: how many jobs, how many have not ended, and whether one
/// waits on the person or failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub total: usize,
    pub open: usize,
    pub needs_you: bool,
    pub failed: bool,
}

impl Summary {
    pub fn new(standings: &[Standing]) -> Self {
        Self {
            total: standings.len(),
            open: standings.iter().filter(|s| s.group != Group::Done).count(),
            needs_you: standings.iter().any(|s| s.group == Group::NeedsYou),
            failed: standings.iter().any(|s| s.failed),
        }
    }

    /// "Activity · 2" while two run, else "Activity".
    pub fn title(&self) -> String {
        if self.open > 0 {
            format!("Activity · {}", self.open)
        } else {
            "Activity".to_owned()
        }
    }
}

/// `items`, oldest first, in their groups: Needs you, Running, then Done.
pub fn grouped<T>(items: Vec<(Standing, T)>) -> Vec<(Group, Vec<(Standing, T)>)> {
    let mut groups: Vec<(Group, Vec<(Standing, T)>)> = Vec::new();
    for item in items {
        match groups.iter_mut().find(|(group, _)| *group == item.0.group) {
            Some((_, members)) => members.push(item),
            None => groups.push((item.0.group, vec![item])),
        }
    }
    groups.sort_by_key(|(group, _)| *group);
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_waits_on_the_person_and_an_install_runs() {
        let login = Job::Login { adds: true };
        assert_eq!(
            standing(login, &Phase::Running, false).group,
            Group::NeedsYou
        );
        assert_eq!(
            standing(Job::Install, &Phase::Running, false).group,
            Group::Running
        );
        assert_eq!(standing(login, &Phase::Running, true).text, "Signed in");
        let ended = standing(login, &Phase::Ended(Some(0)), false);
        assert!(ended.failed && ended.group == Group::Done);
        assert!(!standing(Job::Install, &Phase::Ended(Some(0)), false).failed);
        assert_eq!(
            standing(Job::Install, &Phase::Ended(Some(2)), false).text,
            "Exited with 2"
        );
    }

    #[test]
    fn the_summary_counts_the_jobs_still_open() {
        let jobs = [
            standing(Job::Login { adds: false }, &Phase::Running, false),
            standing(Job::Install, &Phase::Ended(Some(1)), false),
        ];
        let summary = Summary::new(&jobs);
        assert_eq!(summary.title(), "Activity · 1");
        assert!(summary.needs_you && summary.failed);
        assert_eq!(Summary::new(&jobs[1..]).title(), "Activity");
    }

    #[test]
    fn jobs_group_needs_you_first_each_oldest_first() {
        let item = |job, phase: Phase, n| (standing(job, &phase, false), n);
        let groups = grouped(vec![
            item(Job::Install, Phase::Ended(Some(0)), 1),
            item(Job::Install, Phase::Running, 2),
            item(Job::Login { adds: false }, Phase::Running, 3),
            item(Job::Install, Phase::Running, 4),
        ]);
        let shape: Vec<(Group, Vec<i32>)> = groups
            .into_iter()
            .map(|(g, items)| (g, items.into_iter().map(|(_, n)| n).collect()))
            .collect();
        assert_eq!(
            shape,
            [
                (Group::NeedsYou, vec![3]),
                (Group::Running, vec![2, 4]),
                (Group::Done, vec![1]),
            ]
        );
    }
}
