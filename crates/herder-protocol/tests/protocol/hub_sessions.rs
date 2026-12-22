//! Fixtures for every session through the hub: the hub's session index for an agent, and a
//! message to a session on another machine (P39.4), and an answer to one's question
//! or approval request (P39.9).

use herder_protocol::*;

fn person() -> PersonId {
    PersonId::new("0193aaf2-761b-7750-a703-4a745747f547")
}

fn message() -> SessionMessage {
    SessionMessage {
        request_id: 7,
        person: person(),
        session_id: SessionId::new("01J9PADDING"),
        text: "How is the padding fix going?".into(),
        message: AgentMessage {
            sender_session_id: SessionId::new("01J9AGENT"),
            message_id: "padding-1".into(),
            hop_count: 1,
            permission_ceiling: PermissionMode::AutoEdit,
        },
    }
}

fn results() -> Vec<SessionMessageResult> {
    let outcomes = vec![
        SessionMessageOutcome::Delivered {
            queued: true,
            duplicate: false,
        },
        SessionMessageOutcome::Delivered {
            queued: false,
            duplicate: true,
        },
        SessionMessageOutcome::Refused {
            reason: SessionMessageRefusal::NotFound,
            message: "no machine of the hub has session 01J9PADDING".into(),
        },
        SessionMessageOutcome::Refused {
            reason: SessionMessageRefusal::NotAllowed,
            message: "recipient permissions exceed sender permissions".into(),
        },
        SessionMessageOutcome::Refused {
            reason: SessionMessageRefusal::HostBusy {
                retry_after_secs: 60,
            },
            message: "the session's machine is not connected to the hub now".into(),
        },
    ];
    outcomes
        .into_iter()
        .map(|outcome| SessionMessageResult {
            request_id: 7,
            outcome,
        })
        .collect()
}

fn answers() -> Vec<SessionAnswer> {
    [
        SessionAnswerBody::Question {
            question_id: QuestionId::new("q-1"),
            answer: Answer::Choice { index: 0 },
        },
        SessionAnswerBody::Approval {
            approval_id: ApprovalId::new("a-1"),
            decision: ApprovalDecision::Allow,
        },
    ]
    .into_iter()
    .map(|answer| SessionAnswer {
        request_id: 8,
        person: person(),
        session_id: SessionId::new("01J9PADDING"),
        answer,
    })
    .collect()
}

fn answer_results() -> Vec<SessionAnswerResult> {
    [
        SessionAnswerOutcome::Answered,
        SessionAnswerOutcome::Refused {
            reason: SessionMessageRefusal::NotFound,
            message: "session 01J9PADDING has no question q-1".into(),
        },
    ]
    .into_iter()
    .map(|outcome| SessionAnswerResult {
        request_id: 8,
        outcome,
    })
    .collect()
}

/// Every host-sent message of the hub's session index and session messages.
pub fn host() -> Vec<HostMessage> {
    let mut messages = vec![
        HostMessage::ListHubSessions(HubSessionsRequest {
            request_id: 3,
            person: person(),
        }),
        HostMessage::SessionMessage(message()),
    ];
    messages.extend(results().into_iter().map(HostMessage::SessionMessageResult));
    messages.extend(answers().into_iter().map(HostMessage::SessionAnswer));
    messages.extend(
        answer_results()
            .into_iter()
            .map(HostMessage::SessionAnswerResult),
    );
    messages
}

/// Every hub-sent message of the hub's session index and session messages.
pub fn hub() -> Vec<HubMessage> {
    let session = SessionSummary {
        session_id: SessionId::new("01J9PADDING"),
        project_id: ProjectId::new("github.com/herder-sh/herder"),
        chat: false,
        repo: "/Users/alice/herder".into(),
        branch: Some("herder/padding".into()),
        status: SessionStatus::Running,
        prs: Vec::new(),
        parent: None,
        parent_host: None,
        task: None,
        title: Some("Fix the padding".into()),
        summary: None,
        head_seq: 42,
        updated_at: "2026-12-21T12:00:00Z".parse().unwrap(),
        origin: None,
        personal_agent: None,
        schedule_run: None,
    };
    let mut messages = vec![
        HubMessage::HubSessions(HubSessions {
            request_id: 3,
            outcome: HubSessionsOutcome::Listed {
                machines: vec![HubMachine {
                    host_id: HostId::new("01J9MAC"),
                    name: "Studio".into(),
                    online: true,
                    sessions: vec![session],
                }],
            },
        }),
        HubMessage::HubSessions(HubSessions {
            request_id: 4,
            outcome: HubSessionsOutcome::Rejected {
                error: ErrorInfo {
                    code: ErrorCode::Forbidden,
                    message: "the person who prompted this session is not on the hub".into(),
                },
            },
        }),
        HubMessage::SessionMessage(message()),
    ];
    messages.extend(results().into_iter().map(HubMessage::SessionMessageResult));
    messages.extend(answers().into_iter().map(HubMessage::SessionAnswer));
    messages.extend(
        answer_results()
            .into_iter()
            .map(HubMessage::SessionAnswerResult),
    );
    messages
}
