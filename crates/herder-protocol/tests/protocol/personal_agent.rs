//! Fixtures for the personal agent's state on the hub (P39.5).

use herder_protocol::*;

fn at(rfc3339: &str) -> Timestamp {
    rfc3339.parse().unwrap()
}

fn entry_id() -> LedgerEntryId {
    LedgerEntryId::new("01J9ENTRY")
}

fn spec(status: LedgerStatus) -> LedgerEntrySpec {
    LedgerEntrySpec {
        goal: "Fix the padding on the session list".into(),
        session: Some(LedgerSession {
            session_id: SessionId::new("01J9SESSION"),
            host_id: HostId::new("01J9HOST"),
        }),
        status,
        decisions: vec!["Use the system inset, not a fixed 16 points".into()],
        prs: vec!["https://github.com/herder-sh/herder/pull/1300".into()],
        open_questions: vec!["Should the iPad layout match?".into()],
    }
}

fn entry(status: LedgerStatus) -> LedgerEntry {
    LedgerEntry {
        entry_id: entry_id(),
        spec: spec(status),
        created_at: at("2027-01-15T08:00:00Z"),
        updated_at: at("2027-01-15T09:30:00Z"),
    }
}

fn bare_spec() -> LedgerEntrySpec {
    LedgerEntrySpec {
        goal: "Find out why the nightly run failed".into(),
        session: None,
        status: LedgerStatus::Active,
        decisions: Vec::new(),
        prs: Vec::new(),
        open_questions: Vec::new(),
    }
}

fn fact() -> PersonalFact {
    PersonalFact {
        id: FactId::new("01J9FACT"),
        text: "Prefers one PR per issue, squash-merged".into(),
        learned_at: at("2027-01-15T08:00:00Z"),
    }
}

fn agent(named: bool) -> PersonalAgent {
    PersonalAgent {
        enabled: named,
        name: if named { "Rex" } else { DEFAULT_AGENT_NAME }.into(),
        named,
        default_name: DEFAULT_AGENT_NAME.into(),
        prompt: if named {
            "Answer in British English.".into()
        } else {
            String::new()
        },
        session: named.then(|| LedgerSession {
            session_id: SessionId::new("01J9AGENT"),
            host_id: HostId::new("01J9HOST"),
        }),
        waiting: (!named).then(|| "no machine marked 24/7 is online".into()),
    }
}

const STATUSES: [LedgerStatus; 4] = [
    LedgerStatus::Active,
    LedgerStatus::Blocked,
    LedgerStatus::Done,
    LedgerStatus::Dropped,
];

/// The commands a host carries, as their own type.
fn carried() -> Vec<PersonalAgentCommandBody> {
    let mut carried: Vec<PersonalAgentCommandBody> = STATUSES
        .into_iter()
        .map(|status| PersonalAgentCommandBody::PutLedgerEntry {
            entry_id: Some(entry_id()),
            entry: spec(status),
        })
        .collect();
    carried.extend([
        PersonalAgentCommandBody::GetPersonalAgent,
        PersonalAgentCommandBody::SetPersonalAgentName {
            name: Some("Rex".into()),
        },
        PersonalAgentCommandBody::SetPersonalAgentName { name: None },
        PersonalAgentCommandBody::ListLedger,
        PersonalAgentCommandBody::PutLedgerEntry {
            entry_id: None,
            entry: bare_spec(),
        },
        PersonalAgentCommandBody::DeleteLedgerEntry {
            entry_id: entry_id(),
        },
        PersonalAgentCommandBody::GetPersonalMemory,
        PersonalAgentCommandBody::SetPersonalFact {
            fact_id: Some(FactId::new("01J9FACT")),
            text: "Prefers squash merges".into(),
        },
        PersonalAgentCommandBody::SetPersonalFact {
            fact_id: None,
            text: "Works from Vilnius".into(),
        },
        PersonalAgentCommandBody::DeletePersonalFact {
            fact_id: FactId::new("01J9FACT"),
        },
    ]);
    carried
}

pub fn commands() -> Vec<CommandBody> {
    let mut commands: Vec<CommandBody> = carried().into_iter().map(CommandBody::from).collect();
    commands.extend([
        CommandBody::SetPersonalAgentDefaults {
            default_name: "Collie".into(),
            prompt: "Answer in British English.".into(),
        },
        CommandBody::SetPersonalAgentDefaults {
            default_name: "Rex".into(),
            prompt: String::new(),
        },
        CommandBody::SetPersonalAgentEnabled { enabled: true },
        CommandBody::SetPersonalAgentEnabled { enabled: false },
    ]);
    commands
}

pub fn results() -> Vec<CommandResult> {
    vec![
        CommandResult::PersonalAgent {
            agent: agent(false),
        },
        CommandResult::PersonalAgent { agent: agent(true) },
        CommandResult::Ledger {
            entries: STATUSES.into_iter().map(entry).collect(),
        },
        CommandResult::Ledger {
            entries: Vec::new(),
        },
        CommandResult::LedgerEntry {
            entry: LedgerEntry {
                spec: bare_spec(),
                ..entry(LedgerStatus::Active)
            },
        },
        CommandResult::PersonalMemory {
            facts: vec![fact()],
        },
        CommandResult::PersonalMemory { facts: Vec::new() },
    ]
}

pub fn host() -> Vec<HostMessage> {
    carried()
        .into_iter()
        .map(|command| {
            HostMessage::PersonalAgentCommand(PersonalAgentCommand {
                request_id: 9,
                person: PersonId::new("4f1c2b0e-0000-4000-8000-000000000002"),
                command,
            })
        })
        .collect()
}

pub fn hub() -> Vec<HubMessage> {
    let mut outcomes: Vec<PersonalAgentOutcome> = results()
        .into_iter()
        .chain([CommandResult::Applied])
        .map(|result| PersonalAgentOutcome::from_result(result).unwrap())
        .collect();
    outcomes.push(PersonalAgentOutcome::Rejected {
        error: ErrorInfo {
            code: ErrorCode::NotFound,
            message: "your ledger has no entry 01J9ENTRY".into(),
        },
    });
    outcomes
        .into_iter()
        .map(|outcome| {
            HubMessage::PersonalAgentCommandResult(PersonalAgentCommandResult {
                request_id: 9,
                outcome,
            })
        })
        .collect()
}

#[test]
fn a_carried_command_is_the_client_command_of_its_name() {
    for carried in carried() {
        let client = CommandBody::from(carried.clone());
        assert_eq!(
            serde_json::to_value(&carried).unwrap(),
            serde_json::to_value(&client).unwrap()
        );
    }
    for result in results().into_iter().chain([CommandResult::Applied]) {
        let outcome = PersonalAgentOutcome::from_result(result.clone()).unwrap();
        assert_eq!(outcome.into_result(), Ok(result));
    }
    assert_eq!(
        PersonalAgentOutcome::from_result(CommandResult::Schedules {
            schedules: Vec::new(),
        }),
        None
    );
}

#[test]
fn a_ledger_entry_is_flat_on_the_wire() {
    let value = serde_json::to_value(entry(LedgerStatus::Blocked)).unwrap();
    assert_eq!(value["entry_id"], "01J9ENTRY");
    assert_eq!(value["status"], "blocked");
    assert_eq!(
        value["session"],
        serde_json::json!({ "session_id": "01J9SESSION", "host_id": "01J9HOST" })
    );
    let bare = serde_json::to_value(bare_spec()).unwrap();
    assert_eq!(
        bare,
        serde_json::json!({ "goal": "Find out why the nightly run failed", "status": "active" })
    );
    let unnamed = serde_json::to_value(agent(false)).unwrap();
    assert_eq!(
        unnamed,
        serde_json::json!({
            "name": "Collie",
            "default_name": "Collie",
            "waiting": "no machine marked 24/7 is online",
        })
    );
    let running = serde_json::to_value(agent(true)).unwrap();
    assert_eq!(
        running["session"],
        serde_json::json!({ "session_id": "01J9AGENT", "host_id": "01J9HOST" })
    );
}
