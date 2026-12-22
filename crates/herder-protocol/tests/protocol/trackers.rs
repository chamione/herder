//! Fixtures and wire shapes for Basecamp and Jira tasks (P42.1).

use herder_protocol::*;
use serde_json::{Value, json};

fn at(rfc3339: &str) -> Timestamp {
    rfc3339.parse().unwrap()
}

fn project() -> ProjectId {
    ProjectId::new("github.com/herder-sh/herder")
}

fn todo() -> TaskRef {
    TaskRef {
        tracker: Tracker::Basecamp,
        task_id: "7712345".into(),
        url: "https://3.basecamp.com/999/buckets/42/todos/7712345".into(),
    }
}

fn issue() -> TaskRef {
    TaskRef {
        tracker: Tracker::Jira,
        task_id: "HERD-12".into(),
        url: "https://example.atlassian.net/browse/HERD-12".into(),
    }
}

fn connection(method: ConnectionMethod, error: Option<&str>) -> TrackerConnection {
    TrackerConnection {
        method,
        account_name: "herder".into(),
        site: "example.atlassian.net".into(),
        connected_by: PersonId::new("4f1c2b0e-0000-4000-8000-000000000001"),
        connected_at: at("2027-01-14T12:00:00Z"),
        error: error.map(str::to_owned),
    }
}

fn settings() -> ProjectTaskSettings {
    ProjectTaskSettings {
        project_id: project(),
        sources: vec![
            TaskSource {
                tracker: Tracker::Basecamp,
                tracker_project: "42".into(),
                name: "herder".into(),
                filter: Some("1001".into()),
                filter_name: Some("For the agent".into()),
            },
            TaskSource {
                tracker: Tracker::Jira,
                tracker_project: "HERD".into(),
                name: "herder".into(),
                filter: None,
                filter_name: None,
            },
        ],
        template: Some("Do {title} from {url}.".into()),
        at_once: 3,
        provider: Some(Provider::Claude),
        model: Some("opus".into()),
        account_id: Some(AccountId::new("claude-main")),
        permission: PermissionMode::AutoEdit,
    }
}

const STATES: [TaskState; 6] = [
    TaskState::New,
    TaskState::Queued,
    TaskState::Running,
    TaskState::PrOpen,
    TaskState::Failed,
    TaskState::ClosedInTracker,
];

fn task(state: TaskState) -> TrackerTask {
    let ran = state != TaskState::New && state != TaskState::Queued;
    TrackerTask {
        task: if state == TaskState::Running {
            issue()
        } else {
            todo()
        },
        title: "Fix the login screen".into(),
        tracker_project: "42".into(),
        tracker_project_name: "herder".into(),
        section: if state == TaskState::New {
            TaskSection::AssignedToMe
        } else {
            TaskSection::ForTheAgent
        },
        project_id: (state != TaskState::New).then(project),
        state,
        host_id: ran.then(|| HostId::new("01J9HOST")),
        session_id: ran.then(|| SessionId::new("01J9SESSION")),
        pr_url: (state == TaskState::PrOpen)
            .then(|| "https://github.com/herder-sh/herder/pull/1".into()),
        message: (state == TaskState::Failed).then(|| "the run ended without a PR".into()),
    }
}

pub fn commands() -> Vec<CommandBody> {
    let mut commands = Vec::new();
    for tracker in [Tracker::Basecamp, Tracker::Jira] {
        commands.extend([
            CommandBody::GetTrackerIntegration { tracker },
            CommandBody::SetTrackerIntegration {
                tracker,
                enabled: tracker == Tracker::Jira,
            },
            CommandBody::ListTrackerProjects { tracker },
        ]);
        for scope in [ConnectionScope::Yours, ConnectionScope::Project] {
            commands.extend([
                CommandBody::ConnectTracker {
                    tracker,
                    scope,
                    auth: TrackerAuth::Oauth,
                },
                CommandBody::DisconnectTracker { tracker, scope },
            ]);
        }
    }
    commands.extend([
        CommandBody::ConnectTracker {
            tracker: Tracker::Jira,
            scope: ConnectionScope::Project,
            auth: TrackerAuth::ApiToken {
                site: "example.atlassian.net".into(),
                email: "herder@example.com".into(),
                secret: "jira/JIRA_TOKEN".parse().unwrap(),
            },
        },
        CommandBody::GetTaskSettings {
            project_id: project(),
        },
        CommandBody::SetTaskSettings {
            settings: settings(),
        },
        CommandBody::SetTaskSettings {
            settings: ProjectTaskSettings::new(project()),
        },
        CommandBody::ListTasks,
        CommandBody::StartTask {
            tracker: Tracker::Basecamp,
            task_id: "7712345".into(),
            project_id: Some(project()),
        },
        CommandBody::StartTask {
            tracker: Tracker::Jira,
            task_id: "HERD-12".into(),
            project_id: None,
        },
    ]);
    commands
}

pub fn results() -> Vec<CommandResult> {
    vec![
        CommandResult::TrackerIntegration {
            integration: TrackerIntegration {
                tracker: Tracker::Jira,
                enabled: true,
                project_connection: Some(connection(ConnectionMethod::ApiToken, None)),
                your_connection: Some(connection(
                    ConnectionMethod::Oauth,
                    Some("Jira refused to refresh the token: connect again"),
                )),
                error: Some("Jira answered 503".into()),
            },
        },
        CommandResult::TrackerIntegration {
            integration: TrackerIntegration {
                tracker: Tracker::Basecamp,
                enabled: false,
                project_connection: None,
                your_connection: None,
                error: None,
            },
        },
        CommandResult::TrackerAuthorize {
            url: "https://launchpad.37signals.com/authorization/new?type=web_server".into(),
        },
        CommandResult::TrackerProjects {
            projects: vec![
                TrackerProject {
                    id: "42".into(),
                    name: "herder".into(),
                    lists: vec![TrackerList {
                        id: "1001".into(),
                        name: "For the agent".into(),
                    }],
                },
                TrackerProject {
                    id: "HERD".into(),
                    name: "herder".into(),
                    lists: Vec::new(),
                },
            ],
        },
        CommandResult::TaskSettings {
            settings: settings(),
        },
        CommandResult::Tasks {
            tasks: STATES.into_iter().map(task).collect(),
        },
        CommandResult::Task {
            task: task(TaskState::Queued),
        },
        // A run of a task is a hub work run, as a job's is.
        CommandResult::ScheduleRun {
            run: ScheduleRun {
                run_id: RunId::new("01J9TASKRUN"),
                run_for: RunFor::Task(todo()),
                fired_at: at("2027-01-15T01:00:00Z"),
                state: RunState::Running,
                host_id: Some(HostId::new("01J9HOST")),
                session_id: None,
                lease_until: Some(at("2027-01-15T01:05:00Z")),
                ended_at: None,
                message: None,
            },
        },
    ]
}

/// The offers of a task's run: one acting for a person on a set account, one with neither.
pub fn offers() -> Vec<HubMessage> {
    let todo = HubMessage::OfferRun(RunOffer {
        run_id: RunId::new("01J9TASKRUN"),
        run_for: RunFor::Task(todo()),
        name: "Fix the login screen".into(),
        prompt: "This is a basecamp task.".into(),
        project_id: project(),
        provider: None,
        model: None,
        account_id: None,
        permission: PermissionMode::FullAccess,
        person: None,
        checkpoint: Some("refs/herder/runs/01J9TASKRUN".into()),
    });
    vec![
        HubMessage::OfferRun(RunOffer {
            run_id: RunId::new("01J9TASKRUN"),
            run_for: RunFor::Task(issue()),
            name: "Fix the login screen".into(),
            prompt: "This is a jira task at https://example.atlassian.net/browse/HERD-12.".into(),
            project_id: project(),
            provider: Some(Provider::Claude),
            model: None,
            account_id: Some(AccountId::new("claude-main")),
            permission: PermissionMode::FullAccess,
            person: Some(PersonId::new("4f1c2b0e-0000-4000-8000-000000000001")),
            checkpoint: None,
        }),
        todo,
    ]
}

fn wire<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn a_run_carries_its_job_or_its_task_at_its_top_level() {
    let job_run = json!({
        "run_id": "01J9RUN",
        "schedule_id": "01J9SCHEDULE",
        "fired_at": "2027-01-15T01:00:00Z",
        "state": "pending",
    });
    let run: ScheduleRun = serde_json::from_value(job_run.clone()).unwrap();
    assert_eq!(run.run_for, RunFor::Job(ScheduleId::new("01J9SCHEDULE")));
    assert_eq!(wire(&run), job_run, "a job's run keeps its wire form");

    let task_run = json!({
        "run_id": "01J9RUN",
        "task": {
            "tracker": "jira",
            "task_id": "HERD-12",
            "url": "https://example.atlassian.net/browse/HERD-12",
        },
        "fired_at": "2027-01-15T01:00:00Z",
        "state": "pending",
    });
    let run: ScheduleRun = serde_json::from_value(task_run.clone()).unwrap();
    assert_eq!(run.run_for, RunFor::Task(issue()));
    assert_eq!(run.run_for.schedule_id(), None);
    assert_eq!(wire(&run), task_run);

    let neither = json!({"run_id": "r", "fired_at": "2027-01-15T01:00:00Z", "state": "done"});
    assert!(serde_json::from_value::<ScheduleRun>(neither).is_err());
}

#[test]
fn a_task_offer_names_its_task_person_and_account() {
    let HubMessage::OfferRun(offer) = &offers()[0] else {
        unreachable!()
    };
    let value = wire(offer);
    assert_eq!(value["task"]["task_id"], "HERD-12");
    assert!(value.get("schedule_id").is_none());
    assert_eq!(value["account_id"], "claude-main");
    assert_eq!(value["person"], "4f1c2b0e-0000-4000-8000-000000000001");
}

#[test]
fn task_settings_default_to_two_at_once_and_full_access() {
    let settings: ProjectTaskSettings =
        serde_json::from_value(json!({"project_id": "github.com/herder-sh/herder"})).unwrap();
    assert_eq!(settings, ProjectTaskSettings::new(project()));
    assert_eq!(settings.at_once, DEFAULT_TASKS_AT_ONCE);
    assert_eq!(settings.permission, PermissionMode::FullAccess);
    assert_eq!(
        wire(&settings),
        json!({
            "project_id": "github.com/herder-sh/herder",
            "at_once": 2,
            "permission": "full_access",
        })
    );
}

#[test]
fn tracker_commands_have_their_wire_form() {
    assert_eq!(
        wire(&CommandBody::StartTask {
            tracker: Tracker::Jira,
            task_id: "HERD-12".into(),
            project_id: None,
        }),
        json!({"type": "start_task", "tracker": "jira", "task_id": "HERD-12"})
    );
    assert_eq!(
        wire(&CommandBody::ConnectTracker {
            tracker: Tracker::Jira,
            scope: ConnectionScope::Project,
            auth: TrackerAuth::ApiToken {
                site: "example.atlassian.net".into(),
                email: "herder@example.com".into(),
                secret: "jira/JIRA_TOKEN".parse().unwrap(),
            },
        }),
        json!({
            "type": "connect_tracker",
            "tracker": "jira",
            "scope": "project",
            "auth": {
                "method": "api_token",
                "site": "example.atlassian.net",
                "email": "herder@example.com",
                "secret": "jira/JIRA_TOKEN",
            },
        })
    );
    let task = wire(&task(TaskState::ClosedInTracker));
    assert_eq!(
        task["tracker"], "basecamp",
        "the task's ref is at its top level"
    );
    assert_eq!(task["state"], "closed_in_tracker");
    assert_eq!(task["section"], "for_the_agent");
}

#[test]
fn trackers_name_themselves() {
    for tracker in [Tracker::Basecamp, Tracker::Jira] {
        assert_eq!(wire(&tracker), tracker.as_str());
        assert_eq!(Tracker::from_name(tracker.as_str()), Some(tracker));
    }
    assert_eq!(Tracker::from_name("linear"), None);
}
