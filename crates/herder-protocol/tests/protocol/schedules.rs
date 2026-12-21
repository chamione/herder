//! Fixtures for scheduled jobs and the hub work messages (P36.1).

use herder_protocol::*;

fn at(rfc3339: &str) -> Timestamp {
    rfc3339.parse().unwrap()
}

fn spec() -> ScheduleSpec {
    ScheduleSpec {
        name: "Nightly fixes".into(),
        prompt: "Find improvements and fixes, and open a PR for each.".into(),
        when: ScheduleTime::Cron("0 3 * * *".into()),
        timezone: "Europe/Vilnius".into(),
        project_id: ProjectId::new("github.com/herder-sh/herder"),
        provider: Some(Provider::Claude),
        model: Some("opus".into()),
        needs: vec![Need::Macos, Need::Linux, Need::Xcode],
        deadline_secs: DEFAULT_SCHEDULE_DEADLINE_SECS,
    }
}

fn schedule_id() -> ScheduleId {
    ScheduleId::new("01J9SCHEDULE")
}

fn run(state: RunState) -> ScheduleRun {
    let ended = state.is_final();
    ScheduleRun {
        run_id: RunId::new("01J9RUN"),
        schedule_id: schedule_id(),
        fired_at: at("2027-01-15T01:00:00Z"),
        state,
        host_id: Some(HostId::new("01J9HOST")),
        session_id: Some(SessionId::new("01J9SESSION")),
        lease_until: (state == RunState::Running).then(|| at("2027-01-15T01:05:00Z")),
        ended_at: ended.then(|| at("2027-01-15T02:00:00Z")),
        message: (state == RunState::Failed).then(|| "the turn failed".into()),
    }
}

fn summary() -> ScheduleSummary {
    ScheduleSummary {
        schedule: Schedule {
            schedule_id: schedule_id(),
            spec: spec(),
            paused: true,
            created_by: UserId::new("01J9OWNER"),
            created_at: at("2027-01-14T12:00:00Z"),
        },
        next_fire: Some(at("2027-01-16T01:00:00Z")),
        last_run: Some(run(RunState::Done)),
    }
}

/// Every error code, for a refusal of each.
const ERROR_CODES: [ErrorCode; 10] = [
    ErrorCode::BadRequest,
    ErrorCode::Forbidden,
    ErrorCode::NotFound,
    ErrorCode::Conflict,
    ErrorCode::Unsupported,
    ErrorCode::ReadOnly,
    ErrorCode::Internal,
    ErrorCode::AssertionRequired,
    ErrorCode::NeedsDeveloperTools,
    ErrorCode::NeedsGithub,
];

const STATES: [RunState; 6] = [
    RunState::Pending,
    RunState::Running,
    RunState::Done,
    RunState::Failed,
    RunState::Skipped,
    RunState::Missed,
];

pub fn commands() -> Vec<CommandBody> {
    let mut once = spec();
    once.when = ScheduleTime::At(at("2027-02-01T09:30:00Z"));
    once.provider = None;
    once.model = None;
    once.needs = Vec::new();
    vec![
        CommandBody::AddSchedule { spec: spec() },
        CommandBody::AddSchedule { spec: once },
        CommandBody::ListSchedules,
        CommandBody::GetSchedule {
            schedule_id: schedule_id(),
        },
        CommandBody::EditSchedule {
            schedule_id: schedule_id(),
            spec: spec(),
        },
        CommandBody::PauseSchedule {
            schedule_id: schedule_id(),
            paused: true,
        },
        CommandBody::RunSchedule {
            schedule_id: schedule_id(),
        },
        CommandBody::DeleteSchedule {
            schedule_id: schedule_id(),
        },
        CommandBody::GetScheduledJobs,
        CommandBody::SetScheduledJobs {
            enabled: true,
            hosts: vec![HostId::new("01J9HOST")],
        },
        CommandBody::SetScheduledJobs {
            enabled: false,
            hosts: Vec::new(),
        },
    ]
}

pub fn results() -> Vec<CommandResult> {
    vec![
        CommandResult::Schedules {
            schedules: vec![summary()],
        },
        CommandResult::Schedule {
            schedule: Box::new(summary()),
            runs: STATES.into_iter().map(run).collect(),
        },
        CommandResult::ScheduleRun {
            run: run(RunState::Pending),
        },
    ]
}

/// The Scheduled jobs integration's answers, which no host carries for a person.
pub fn integration_results() -> Vec<CommandResult> {
    vec![
        CommandResult::ScheduledJobs {
            integration: ScheduledJobs {
                enabled: true,
                machines: vec![
                    JobsMachine {
                        host_id: HostId::new("01J9HOST"),
                        host_name: "studio".into(),
                        online: true,
                        allowed: true,
                    },
                    JobsMachine {
                        host_id: HostId::new("01J9LAPTOP"),
                        host_name: "work laptop".into(),
                        online: false,
                        allowed: false,
                    },
                ],
            },
        },
        CommandResult::ScheduledJobs {
            integration: ScheduledJobs {
                enabled: false,
                machines: Vec::new(),
            },
        },
    ]
}

pub fn server() -> Vec<ServerMessage> {
    vec![ServerMessage::Schedules {
        schedules: vec![summary()],
    }]
}

pub fn host() -> Vec<HostMessage> {
    let run_id = || RunId::new("01J9RUN");
    let modes = [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
    ];
    let mut messages: Vec<HostMessage> = modes
        .into_iter()
        .map(|max_permission| {
            HostMessage::HostFacts(HostFacts {
                os: "linux".into(),
                arch: "x86_64".into(),
                xcode: false,
                providers: Vec::new(),
                accounts: vec![AccountHeadroom {
                    account_id: AccountId::new("codex-main"),
                    provider: Provider::Codex,
                    headroom: None,
                }],
                projects: Vec::new(),
                running_sessions: 0,
                owners: Vec::new(),
                members: Vec::new(),
                max_permission,
            })
        })
        .collect();
    messages.extend([
        HostMessage::HostFacts(HostFacts {
            os: "macos".into(),
            arch: "aarch64".into(),
            xcode: true,
            providers: vec![Provider::Claude, Provider::Codex],
            accounts: vec![AccountHeadroom {
                account_id: AccountId::new("claude-main"),
                provider: Provider::Claude,
                headroom: Some(64),
            }],
            projects: vec![ProjectId::new("github.com/herder-sh/herder")],
            running_sessions: 2,
            owners: vec![PersonId::new("4f1c2b0e-0000-4000-8000-000000000001")],
            members: vec![PersonId::new("4f1c2b0e-0000-4000-8000-000000000002")],
            max_permission: PermissionMode::FullAccess,
        }),
        HostMessage::AcceptRun { run_id: run_id() },
        HostMessage::DeclineRun { run_id: run_id() },
        HostMessage::RenewRunLease { run_id: run_id() },
        HostMessage::RunUpdate {
            run_id: run_id(),
            update: RunUpdate::Started {
                session_id: SessionId::new("01J9SESSION"),
            },
        },
        HostMessage::RunUpdate {
            run_id: run_id(),
            update: RunUpdate::Done,
        },
        HostMessage::RunUpdate {
            run_id: run_id(),
            update: RunUpdate::Failed {
                message: "the turn failed".into(),
            },
        },
        HostMessage::ReleaseRun {
            run_id: run_id(),
            reason: ReleaseReason::NoAccount,
            checkpoint: Some("herder/checkpoint-01J9RUN".into()),
        },
        HostMessage::ReleaseRun {
            run_id: run_id(),
            reason: ReleaseReason::Stopping,
            checkpoint: None,
        },
    ]);
    let carried = [
        ScheduleCommandBody::AddSchedule { spec: spec() },
        ScheduleCommandBody::ListSchedules,
        ScheduleCommandBody::GetSchedule {
            schedule_id: schedule_id(),
        },
        ScheduleCommandBody::EditSchedule {
            schedule_id: schedule_id(),
            spec: spec(),
        },
        ScheduleCommandBody::PauseSchedule {
            schedule_id: schedule_id(),
            paused: false,
        },
        ScheduleCommandBody::RunSchedule {
            schedule_id: schedule_id(),
        },
        ScheduleCommandBody::DeleteSchedule {
            schedule_id: schedule_id(),
        },
    ]
    .into_iter()
    .chain(super::placement::carried());
    messages.extend(carried.into_iter().map(|command| {
        HostMessage::ScheduleCommand(ScheduleCommand {
            request_id: 7,
            person: PersonId::new("4f1c2b0e-0000-4000-8000-000000000001"),
            command,
        })
    }));
    messages
}

pub fn hub() -> Vec<HubMessage> {
    let modes = [
        PermissionMode::ReadOnly,
        PermissionMode::Ask,
        PermissionMode::AutoEdit,
    ];
    let offers = modes.into_iter().map(|permission| {
        HubMessage::OfferRun(RunOffer {
            run_id: RunId::new("01J9RUN"),
            schedule_id: schedule_id(),
            name: "Nightly fixes".into(),
            prompt: "Find improvements and fixes.".into(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            provider: None,
            model: None,
            permission,
            checkpoint: None,
        })
    });
    let mut messages: Vec<HubMessage> = offers.collect();
    messages.extend([
        HubMessage::OfferRun(RunOffer {
            run_id: RunId::new("01J9RUN"),
            schedule_id: schedule_id(),
            name: "Nightly fixes".into(),
            prompt: "Find improvements and fixes, and open a PR for each.".into(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            provider: Some(Provider::Claude),
            model: Some("opus".into()),
            permission: PermissionMode::FullAccess,
            checkpoint: Some("herder/checkpoint-01J9RUN".into()),
        }),
        HubMessage::RunLease {
            run_id: RunId::new("01J9RUN"),
            until: at("2027-01-15T01:05:00Z"),
        },
        HubMessage::RunWithdrawn {
            run_id: RunId::new("01J9RUN"),
        },
    ]);
    let mut outcomes: Vec<ScheduleCommandOutcome> = results()
        .into_iter()
        .chain([CommandResult::Applied])
        .map(|result| ScheduleCommandOutcome::from_result(result).unwrap())
        .collect();
    outcomes.extend(super::placement::outcomes());
    outcomes.extend(
        ERROR_CODES
            .into_iter()
            .map(|code| ScheduleCommandOutcome::Rejected {
                error: ErrorInfo {
                    code,
                    message: "changing the hub's scheduled jobs is for its owners only".into(),
                },
            }),
    );
    messages.extend(outcomes.into_iter().map(|outcome| {
        HubMessage::ScheduleCommandResult(ScheduleCommandResult {
            request_id: 7,
            outcome,
        })
    }));
    messages
}

#[test]
fn a_carried_command_is_the_client_command_of_its_name() {
    let carried = ScheduleCommandBody::PauseSchedule {
        schedule_id: schedule_id(),
        paused: true,
    };
    let client = CommandBody::from(carried.clone());
    assert_eq!(
        serde_json::to_value(&carried).unwrap(),
        serde_json::to_value(&client).unwrap()
    );
    for result in results().into_iter().chain([CommandResult::Applied]) {
        let outcome = ScheduleCommandOutcome::from_result(result.clone()).unwrap();
        assert_eq!(outcome.into_result(), Ok(result));
    }
    assert_eq!(
        ScheduleCommandOutcome::from_result(CommandResult::Directory {
            path: "/home/dev".into(),
            entries: Vec::new(),
        }),
        None
    );
}

#[test]
fn a_spec_without_a_deadline_waits_twelve_hours() {
    let spec: ScheduleSpec = serde_json::from_value(serde_json::json!({
        "name": "Nightly fixes",
        "prompt": "Fix things.",
        "when": { "cron": "0 3 * * *" },
        "timezone": "Europe/Vilnius",
        "project_id": "github.com/herder-sh/herder",
    }))
    .unwrap();
    assert_eq!(spec.deadline_secs, 12 * 60 * 60);
    assert!(spec.needs.is_empty());
    assert_eq!(spec.provider, None);
}

#[test]
fn a_job_is_flat_on_the_wire() {
    let value = serde_json::to_value(summary()).unwrap();
    assert_eq!(value["schedule_id"], "01J9SCHEDULE");
    assert_eq!(value["when"], serde_json::json!({ "cron": "0 3 * * *" }));
    assert_eq!(
        value["needs"],
        serde_json::json!(["macos", "linux", "xcode"])
    );
    assert_eq!(value["last_run"]["state"], "done");
    let once = ScheduleTime::At(at("2027-02-01T09:30:00Z"));
    assert_eq!(
        serde_json::to_value(once).unwrap(),
        serde_json::json!({ "at": "2027-02-01T09:30:00Z" })
    );
}
