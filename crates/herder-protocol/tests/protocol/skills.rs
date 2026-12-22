//! Fixtures for skills on the hub (P41.1).

use herder_protocol::*;

fn files() -> Vec<SkillFile> {
    vec![
        SkillFile {
            path: "SKILL.md".into(),
            data: Bytes(b"---\nname: grilling\ndescription: Grill the plan.\n---\n".to_vec()),
            executable: false,
        },
        SkillFile {
            path: "scripts/ask.sh".into(),
            data: Bytes(b"#!/bin/sh\n".to_vec()),
            executable: true,
        },
    ]
}

/// A write of every kind.
pub fn host() -> Vec<HostMessage> {
    let writes = [
        SkillWriteBody::Put {
            name: "grilling".into(),
            files: files(),
        },
        SkillWriteBody::Delete {
            name: "grilling".into(),
        },
        SkillWriteBody::SetEnabled {
            name: "grilling".into(),
            enabled: false,
        },
        SkillWriteBody::Upload {
            name: "grilling".into(),
            files: files(),
            enabled: true,
        },
    ];
    writes
        .into_iter()
        .zip(1..)
        .map(|(write, request_id)| HostMessage::SkillWrite(SkillWrite { request_id, write }))
        .collect()
}

/// The library, empty and full, and both answers to a write.
pub fn hub() -> Vec<HubMessage> {
    vec![
        HubMessage::Skills { skills: Vec::new() },
        HubMessage::Skills {
            skills: vec![HubSkill {
                name: "grilling".into(),
                enabled: true,
                files: files(),
                updated_at: "2026-12-22T09:00:00Z".parse().unwrap(),
            }],
        },
        HubMessage::SkillWriteResult(SkillWriteResult {
            request_id: 1,
            outcome: SkillWriteOutcome::Applied,
        }),
        HubMessage::SkillWriteResult(SkillWriteResult {
            request_id: 2,
            outcome: SkillWriteOutcome::Refused {
                error: ErrorInfo {
                    code: ErrorCode::NotFound,
                    message: "the library has no skill grilling".into(),
                },
            },
        }),
    ]
}
