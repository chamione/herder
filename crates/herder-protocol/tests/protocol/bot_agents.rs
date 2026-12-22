//! Fixtures for bots that talk to the sender's personal agent (P39.8, P39.11).

use herder_protocol::*;

fn person() -> PersonId {
    PersonId::new("0193aaf2-761b-7750-a703-4a745747f547")
}

fn thread() -> ThreadLink {
    ThreadLink {
        kind: BotKind::Slack,
        bot_id: BotId::new("trash-can"),
        channel_id: "C012AB3CD".into(),
        thread_id: "1700000000.000100".into(),
        url: Some("https://example.slack.com/archives/C012AB3CD/p1700000000000100".into()),
    }
}

/// A prompt as the bot's host sends it, without the agent's session.
fn prompt() -> AgentPrompt {
    AgentPrompt {
        request_id: 5,
        person: person(),
        session_id: None,
        prompt_id: None,
        thread: thread(),
        question_id: None,
        text: "How is the padding fix going?".into(),
        images: vec![Image {
            media_type: "image/png".into(),
            data: Bytes(vec![0x89, b'P', b'N', b'G']),
        }],
        files: vec![PromptFile {
            name: "notes.txt".into(),
            data: Bytes(b"notes".to_vec()),
        }],
    }
}

fn results() -> Vec<AgentPromptResult> {
    [
        AgentPromptOutcome::Delivered {
            queued: true,
            answered: false,
        },
        AgentPromptOutcome::Delivered {
            queued: false,
            answered: false,
        },
        AgentPromptOutcome::Delivered {
            queued: false,
            answered: true,
        },
        AgentPromptOutcome::Refused {
            message: "hub work is off on this hub".into(),
        },
    ]
    .into_iter()
    .map(|outcome| AgentPromptResult {
        request_id: 5,
        outcome,
    })
    .collect()
}

/// Every host-sent message of bots talking to personal agents.
pub fn host() -> Vec<HostMessage> {
    let mut messages = vec![
        HostMessage::AgentPrompt(prompt()),
        HostMessage::AgentStop(AgentStop {
            request_id: 6,
            person: person(),
            session_id: None,
        }),
    ];
    messages.extend(results().into_iter().map(HostMessage::AgentPromptResult));
    messages
}

/// Every hub-sent message of bots talking to personal agents.
pub fn hub() -> Vec<HubMessage> {
    let forwarded = AgentPrompt {
        request_id: 9,
        session_id: Some(SessionId::new("01J9AGENT")),
        prompt_id: Some(PromptId::new("01J9PROMPT")),
        ..prompt()
    };
    let answer = AgentPrompt {
        request_id: 11,
        session_id: Some(SessionId::new("01J9AGENT")),
        question_id: Some(QuestionId::new("toolu_01")),
        text: "B".into(),
        images: Vec::new(),
        files: Vec::new(),
        ..prompt()
    };
    let stop = AgentStop {
        request_id: 10,
        person: person(),
        session_id: Some(SessionId::new("01J9AGENT")),
    };
    let mut messages = vec![
        HubMessage::AgentPrompt(forwarded),
        HubMessage::AgentPrompt(answer),
        HubMessage::AgentStop(stop),
    ];
    messages.extend(results().into_iter().map(HubMessage::AgentPromptResult));
    messages.extend([true, false].map(|reply| {
        HubMessage::AgentPost(AgentPost {
            person: person(),
            thread: thread(),
            text: "The padding fix is merged.".into(),
            reply,
        })
    }));
    messages
}
