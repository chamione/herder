//! Every session through the hub (`docs/specs/personal-agent.md`, Decided in P39.4).
//!
//! # On the asking host
//!
//! `overview` adds, when this host has a hub, every other machine of the hub with its sessions,
//! as the hub lists them for the person who prompted the agent's session. With the hub out of
//! reach, or the person unknown to it, it says why in `machines_unavailable` and lists this
//! host as today.
//!
//! `send_session` to a session this host does not have goes through the hub, for the same
//! person: the host works out the message's sender, key, relay depth and permission ceiling
//! from the sender's journal as for a session here, and the receiving host checks them as for
//! one of its own.
//!
//! An agent's `command` `answer_question` or `answer_approval` for a session this host does
//! not have goes through the hub the same way (Decided in P39.9), as a `session_answer`.
//!
//! # On the receiving host
//!
//! A `session_message` is delivered for the person it names with their role here: a person
//! not on this host is refused. Delivery then is the same as from a session here: the same
//! dedupe by sender and key, the same permission check and relay limit.
//!
//! A `session_answer` is answered as its person, with their role here, as their app would.

use std::time::Duration;

use herder_protocol::{
    AgentMessage, CommandBody, CommandResult, ErrorCode as Command, HostMessage, HubMachine,
    HubMessage, HubSessionsOutcome, HubSessionsRequest, PersonId, SessionAnswer, SessionAnswerBody,
    SessionAnswerOutcome, SessionAnswerResult, SessionId, SessionMessage, SessionMessageOutcome,
    SessionMessageRefusal, SessionMessageResult, UserId,
};
use herder_tasktools::{ErrorCode, SendSessionOutput, ToolError};
use tokio::sync::oneshot;

use super::SessionManager;
use super::remote_children::Asked;

/// How long `overview` waits for the hub's session index.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `send_session` waits for the session's machine.
const SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// Seconds an agent is told to wait when the hub or the session's machine is out of reach.
const RETRY_AFTER_SECS: u32 = 60;

impl SessionManager {
    /// The hub's other machines with their sessions, for `overview` of `caller`; why there are
    /// none though this host has a hub. Nothing without a hub.
    pub(super) async fn hub_machines(
        &self,
        caller: &SessionId,
    ) -> (Vec<HubMachine>, Option<String>) {
        let remote = self.remote_children();
        let (host, connected) = remote.reach();
        if host.is_none() {
            return (Vec::new(), None);
        }
        let person = match self.hub_person(caller).await {
            Ok(person) => person,
            Err(error) => return (Vec::new(), Some(error.message)),
        };
        let unreachable = || {
            Some(
                "this machine cannot reach its hub now, so the hub's other machines are not \
                 listed; try again later"
                    .to_owned(),
            )
        };
        if !connected {
            return (Vec::new(), unreachable());
        }
        let (answer, answered) = oneshot::channel();
        let message = |request_id| {
            HostMessage::ListHubSessions(HubSessionsRequest {
                request_id,
                person: person.clone(),
            })
        };
        if !remote.ask(message, Asked::Sessions(answer)) {
            return (Vec::new(), unreachable());
        }
        match tokio::time::timeout(LIST_TIMEOUT, answered).await {
            Ok(Ok(HubSessionsOutcome::Listed { machines })) => (machines, None),
            Ok(Ok(HubSessionsOutcome::Rejected { error })) => (Vec::new(), Some(error.message)),
            Ok(Err(_)) => (Vec::new(), unreachable()),
            // A hub older than this skips the request.
            Err(_) => (
                Vec::new(),
                Some(
                    "this machine's hub did not answer; it may run a herder too old to list its \
                     machines' sessions, so update it"
                        .into(),
                ),
            ),
        }
    }

    /// `send_session` from `caller` to `session_id`, which this host does not have: through
    /// the hub, when this host has one. `None` without a hub.
    pub(super) async fn send_hub_session(
        &self,
        caller: &SessionId,
        session_id: &SessionId,
        text: String,
        message: AgentMessage,
    ) -> Option<Result<SendSessionOutput, ToolError>> {
        let remote = self.remote_children();
        let (host, connected) = remote.reach();
        host.as_ref()?;
        let person = match self.hub_person(caller).await {
            Ok(person) => person,
            Err(error) => return Some(Err(error)),
        };
        let unreachable = || {
            ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "this machine cannot reach its hub now, so session {session_id} on another \
                     machine cannot be reached; retry in {RETRY_AFTER_SECS} seconds"
                ),
            )
        };
        if !connected {
            return Some(Err(unreachable()));
        }
        let (answer, answered) = oneshot::channel();
        let sent = |request_id| {
            HostMessage::SessionMessage(SessionMessage {
                request_id,
                person: person.clone(),
                session_id: session_id.clone(),
                text: text.clone(),
                message: message.clone(),
            })
        };
        if !remote.ask(sent, Asked::Message(answer)) {
            return Some(Err(unreachable()));
        }
        Some(match tokio::time::timeout(SEND_TIMEOUT, answered).await {
            Ok(Ok(SessionMessageOutcome::Delivered { queued, duplicate })) => {
                Ok(SendSessionOutput { queued, duplicate })
            }
            Ok(Ok(SessionMessageOutcome::Refused { reason, message })) => {
                Err(refused(reason, message))
            }
            Ok(Err(_)) => Err(unreachable()),
            Err(_) => Err(ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "the machine of session {session_id} did not answer within \
                     {SEND_TIMEOUT:?}; retry with the same message_id in {RETRY_AFTER_SECS} \
                     seconds, which delivers it once"
                ),
            )),
        })
    }

    /// `command` from `caller`, when it answers a question or an approval request of a session
    /// this host does not have: through the hub, when this host has one. `None` for any other
    /// command, a session here, or without a hub.
    pub(super) async fn answer_hub_session(
        &self,
        caller: &SessionId,
        command: &CommandBody,
    ) -> Option<Result<CommandResult, ToolError>> {
        let (session_id, answer) = match command {
            CommandBody::AnswerQuestion {
                session_id,
                question_id,
                answer,
                images,
                files,
            } => {
                let body = SessionAnswerBody::Question {
                    question_id: question_id.clone(),
                    answer: answer.clone(),
                };
                (session_id, (body, images.len() + files.len()))
            }
            CommandBody::AnswerApproval {
                session_id,
                approval_id,
                decision,
            } => {
                let body = SessionAnswerBody::Approval {
                    approval_id: approval_id.clone(),
                    decision: *decision,
                };
                (session_id, (body, 0))
            }
            _ => return None,
        };
        let (answer, attachments) = answer;
        match self.inner.journal.session(session_id.clone()).await {
            Ok(None) => {}
            Ok(Some(_)) => return None,
            Err(err) => return Some(Err(super::tasks::tool_internal(format!("{err:#}")))),
        }
        let remote = self.remote_children();
        let (host, connected) = remote.reach();
        host.as_ref()?;
        if attachments > 0 {
            return Some(Err(ToolError::new(
                ErrorCode::InvalidArguments,
                format!(
                    "session {session_id} is on another machine, which an answer reaches without \
                     images or files; answer in text"
                ),
            )));
        }
        let person = match self.hub_person(caller).await {
            Ok(person) => person,
            Err(error) => return Some(Err(error)),
        };
        let unreachable = || {
            ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "this machine cannot reach its hub now, so session {session_id} on another \
                     machine cannot be answered; retry in {RETRY_AFTER_SECS} seconds"
                ),
            )
        };
        if !connected {
            return Some(Err(unreachable()));
        }
        let (sent, answered) = oneshot::channel();
        let message = |request_id| {
            HostMessage::SessionAnswer(SessionAnswer {
                request_id,
                person: person.clone(),
                session_id: session_id.clone(),
                answer: answer.clone(),
            })
        };
        if !remote.ask(message, Asked::Answer(sent)) {
            return Some(Err(unreachable()));
        }
        Some(match tokio::time::timeout(SEND_TIMEOUT, answered).await {
            Ok(Ok(SessionAnswerOutcome::Answered)) => Ok(CommandResult::Applied),
            Ok(Ok(SessionAnswerOutcome::Refused { reason, message })) => {
                Err(refused(reason, message))
            }
            Ok(Err(_)) => Err(unreachable()),
            Err(_) => Err(ToolError::host_busy(
                RETRY_AFTER_SECS,
                format!(
                    "the machine of session {session_id} did not answer within \
                     {SEND_TIMEOUT:?}; check its requests with `overview` before answering again"
                ),
            )),
        })
    }

    /// The person the agent of `caller` acts for, as the hub knows them: the user who prompted
    /// it, who must be a person with a role here.
    async fn hub_person(&self, caller: &SessionId) -> Result<PersonId, ToolError> {
        let user_id = self.acts_for(caller.clone()).await?;
        self.hub_work()
            .and_then(|work| work.auth().person_of(&user_id))
            .ok_or_else(|| {
                ToolError::new(
                    ErrorCode::NotAllowed,
                    "the user you act for has not signed in with a passkey on this machine, so \
                     the hub does not know them; ask them to sign in in a herder app",
                )
            })
    }

    /// Takes one of the hub's messages about sessions on other machines. A delivery happens
    /// in the background; its result goes out when ready.
    pub(crate) async fn hub_session_message(&self, message: HubMessage) {
        let remote = self.remote_children();
        match message {
            HubMessage::HubSessions(result) => {
                if let Some(Asked::Sessions(answer)) = remote.answered(result.request_id) {
                    let _ = answer.send(result.outcome);
                }
            }
            HubMessage::SessionMessageResult(result) => {
                if let Some(Asked::Message(answer)) = remote.answered(result.request_id) {
                    let _ = answer.send(result.outcome);
                }
            }
            HubMessage::SessionAnswerResult(result) => {
                if let Some(Asked::Answer(answer)) = remote.answered(result.request_id) {
                    let _ = answer.send(result.outcome);
                }
            }
            HubMessage::SessionAnswer(answer) => {
                let manager = self.clone();
                tokio::spawn(async move {
                    let request_id = answer.request_id;
                    let outcome = manager.take_session_answer(answer).await;
                    manager
                        .remote_children()
                        .send(HostMessage::SessionAnswerResult(SessionAnswerResult {
                            request_id,
                            outcome,
                        }));
                });
            }
            HubMessage::SessionMessage(message) => {
                let manager = self.clone();
                tokio::spawn(async move {
                    let request_id = message.request_id;
                    let outcome = manager.take_session_message(message).await;
                    manager
                        .remote_children()
                        .send(HostMessage::SessionMessageResult(SessionMessageResult {
                            request_id,
                            outcome,
                        }));
                });
            }
            _ => {}
        }
    }

    /// Delivers `message` from a session on another machine, for its person with their role
    /// here.
    async fn take_session_message(&self, message: SessionMessage) -> SessionMessageOutcome {
        let refuse = |reason, message: String| SessionMessageOutcome::Refused { reason, message };
        let user_id = UserId::new(message.person.as_str());
        let role = self.hub_work().and_then(|work| work.auth().role(&user_id));
        let Some(role) = role else {
            return refuse(
                SessionMessageRefusal::NotAllowed,
                format!(
                    "the person who prompted your session is not on the machine that has \
                     session {}, so you cannot reach it",
                    message.session_id
                ),
            );
        };
        let prompt = CommandBody::SendPrompt {
            session_id: message.session_id.clone(),
            text: message.text.clone(),
            images: Vec::new(),
            files: Vec::new(),
        };
        if let Err(error) = crate::auth::authorize(role, &prompt) {
            return refuse(SessionMessageRefusal::NotAllowed, error.message);
        }
        match self
            .deliver_agent_message(&message.session_id, message.text, message.message)
            .await
        {
            Ok(SendSessionOutput { queued, duplicate }) => {
                SessionMessageOutcome::Delivered { queued, duplicate }
            }
            Err(error) if error.code == Command::NotFound => {
                refuse(SessionMessageRefusal::NotFound, error.message)
            }
            Err(error) => refuse(SessionMessageRefusal::NotAllowed, error.message),
        }
    }
}

impl SessionManager {
    /// Answers `answer` from an agent on another machine, as its person with their role here.
    async fn take_session_answer(&self, answer: SessionAnswer) -> SessionAnswerOutcome {
        let refuse = |reason, message: String| SessionAnswerOutcome::Refused { reason, message };
        let user_id = UserId::new(answer.person.as_str());
        let role = self.hub_work().and_then(|work| work.auth().role(&user_id));
        let Some(role) = role else {
            return refuse(
                SessionMessageRefusal::NotAllowed,
                format!(
                    "the person you act for is not on the machine that has session {}, so you \
                     cannot answer it",
                    answer.session_id
                ),
            );
        };
        let session_id = answer.session_id;
        let command = match answer.answer {
            SessionAnswerBody::Question {
                question_id,
                answer,
            } => CommandBody::AnswerQuestion {
                session_id,
                question_id,
                answer,
                images: Vec::new(),
                files: Vec::new(),
            },
            SessionAnswerBody::Approval {
                approval_id,
                decision,
            } => CommandBody::AnswerApproval {
                session_id,
                approval_id,
                decision,
            },
        };
        if let Err(error) = crate::auth::authorize(role, &command) {
            return refuse(SessionMessageRefusal::NotAllowed, error.message);
        }
        match self.handle(user_id, command).await {
            Ok(_) => SessionAnswerOutcome::Answered,
            Err(error) if error.code == Command::NotFound => {
                refuse(SessionMessageRefusal::NotFound, error.message)
            }
            Err(error) => refuse(SessionMessageRefusal::NotAllowed, error.message),
        }
    }
}

/// A refusal from the hub or the session's machine as the agent gets it.
fn refused(reason: SessionMessageRefusal, message: String) -> ToolError {
    match reason {
        SessionMessageRefusal::NotFound => ToolError::new(ErrorCode::NotFound, message),
        SessionMessageRefusal::NotAllowed => ToolError::new(ErrorCode::NotAllowed, message),
        SessionMessageRefusal::HostBusy { retry_after_secs } => {
            ToolError::host_busy(retry_after_secs, message)
        }
    }
}
