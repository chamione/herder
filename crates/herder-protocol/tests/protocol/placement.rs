//! Fixtures for sessions the hub places on the best machine (P39.1).

use herder_protocol::*;

fn spec() -> PlacementSpec {
    PlacementSpec {
        project_id: ProjectId::new("github.com/herder-sh/herder"),
        provider: Provider::Claude,
        model: Some("opus".into()),
        permission_mode: Some(PermissionMode::AutoEdit),
        needs: vec![Need::Macos, Need::Xcode],
        prompt: Some("Fix the padding on the session list.".into()),
        images: vec![Image {
            media_type: "image/png".into(),
            data: Bytes(vec![0x89, b'P', b'N', b'G']),
        }],
        files: vec![PromptFile {
            name: "notes.txt".into(),
            data: Bytes(b"8pt, not 12".to_vec()),
        }],
    }
}

fn bare() -> PlacementSpec {
    PlacementSpec {
        project_id: ProjectId::new("github.com/herder-sh/herder"),
        provider: Provider::Codex,
        model: None,
        permission_mode: None,
        needs: Vec::new(),
        prompt: None,
        images: Vec::new(),
        files: Vec::new(),
    }
}

fn placement_id() -> PlacementId {
    PlacementId::new("01J9PLACEMENT")
}

fn person() -> PersonId {
    PersonId::new("4f1c2b0e-0000-4000-8000-000000000001")
}

const REASONS: [WaitReason; 6] = [
    WaitReason::NoMachine,
    WaitReason::Needs,
    WaitReason::NotCloned,
    WaitReason::NoAccount,
    WaitReason::NoRoom,
    WaitReason::Refused,
];

/// A placement in every state, waiting for every reason.
pub fn placements() -> Vec<Placement> {
    let states = REASONS
        .into_iter()
        .map(|reason| PlacementState::Waiting {
            reason,
            message: "no online machine has herder cloned".into(),
        })
        .chain([
            PlacementState::Starting {
                host_id: HostId::new("01J9HOST"),
            },
            PlacementState::Placed {
                host_id: HostId::new("01J9HOST"),
                session_id: SessionId::new("01J9SESSION"),
            },
        ]);
    states
        .map(|state| Placement {
            placement_id: placement_id(),
            person_id: person(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            provider: Provider::Claude,
            needs: vec![Need::Linux],
            requested_at: "2027-01-15T01:00:00Z".parse().unwrap(),
            state,
        })
        .collect()
}

pub fn commands() -> Vec<CommandBody> {
    vec![
        CommandBody::PlaceSession { spec: spec() },
        CommandBody::PlaceSession { spec: bare() },
        CommandBody::ListPlacements,
        CommandBody::CancelPlacement {
            placement_id: placement_id(),
        },
    ]
}

pub fn results() -> Vec<CommandResult> {
    let mut results: Vec<CommandResult> = placements()
        .into_iter()
        .map(|placement| CommandResult::Placement { placement })
        .collect();
    results.push(CommandResult::Placements {
        placements: placements(),
    });
    results
}

pub fn server() -> Vec<ServerMessage> {
    vec![
        ServerMessage::Placements {
            placements: Vec::new(),
        },
        ServerMessage::Placements {
            placements: placements(),
        },
    ]
}

pub fn carried() -> Vec<ScheduleCommandBody> {
    vec![
        ScheduleCommandBody::PlaceSession { spec: spec() },
        ScheduleCommandBody::ListPlacements,
        ScheduleCommandBody::CancelPlacement {
            placement_id: placement_id(),
        },
    ]
}

pub fn outcomes() -> Vec<ScheduleCommandOutcome> {
    results()
        .into_iter()
        .map(|result| ScheduleCommandOutcome::from_result(result).unwrap())
        .collect()
}

pub fn host() -> Vec<HostMessage> {
    [
        PlacedSessionOutcome::Started {
            session_id: SessionId::new("01J9SESSION"),
        },
        PlacedSessionOutcome::Refused {
            message: "you are not a person on this machine".into(),
        },
    ]
    .into_iter()
    .map(|outcome| {
        HostMessage::PlacedSessionStarted(PlacedSessionResult {
            placement_id: placement_id(),
            outcome,
        })
    })
    .collect()
}

pub fn hub() -> Vec<HubMessage> {
    let mut messages: Vec<HubMessage> = [spec(), bare()]
        .into_iter()
        .map(|spec| {
            HubMessage::StartPlacedSession(PlacedSessionStart {
                placement_id: placement_id(),
                person_id: person(),
                spec,
            })
        })
        .collect();
    messages.push(HubMessage::StartPersonalAgent(PersonalAgentStart {
        placement_id: placement_id(),
        person_id: person(),
        prompt: "You are Collie, carrying on: your ledger has one entry.".into(),
    }));
    messages
}

#[test]
fn a_carried_placement_command_is_the_client_command_of_its_name() {
    for (carried, client) in carried().into_iter().zip([
        commands().remove(0),
        CommandBody::ListPlacements,
        CommandBody::CancelPlacement {
            placement_id: placement_id(),
        },
    ]) {
        assert_eq!(
            serde_json::to_value(&carried).unwrap(),
            serde_json::to_value(CommandBody::from(carried.clone())).unwrap()
        );
        assert_eq!(CommandBody::from(carried), client);
    }
    for result in results() {
        let outcome = ScheduleCommandOutcome::from_result(result.clone()).unwrap();
        assert_eq!(outcome.into_result(), Ok(result));
    }
}

#[test]
fn a_waiting_placement_is_flat_on_the_wire() {
    let value = serde_json::to_value(&placements()[2]).unwrap();
    assert_eq!(
        value["state"],
        serde_json::json!({
            "state": "waiting",
            "reason": "not_cloned",
            "message": "no online machine has herder cloned",
        })
    );
    let spec: PlacementSpec = serde_json::from_value(serde_json::json!({
        "project_id": "github.com/herder-sh/herder",
        "provider": "codex",
    }))
    .unwrap();
    assert_eq!(spec, bare());
}
