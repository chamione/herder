//! Bots talk to the sender's personal agent (`docs/specs/personal-agent.md`, Decided in P39.8;
//! [`herder_protocol::bot_agents`]).
//!
//! # On the bot's host
//!
//! A bot sends a person's message to the hub with [`SessionManager::prompt_agent`], for the
//! person the sender is on the hub ([`SessionManager::person_on_hub`]), and hears what the
//! agents say in its threads from [`SessionManager::agent_posts`].
//!
//! # On the agent's host
//!
//! A prompt the hub forwards is sent to the agent as a prompt from its person, with their role
//! here: a person not on this host, or a session that is not their live agent, is refused. One
//! the hub forwards as the answer to the agent's question answers it, while it is open; a stop
//! interrupts the agent's running turn.

use std::time::Duration;

use herder_protocol::{
    AgentPost, AgentPrompt, AgentPromptOutcome, AgentPromptResult, AgentStop, Answer, CommandBody,
    HostMessage, HubMessage, PersonId, Role, SessionId, SessionStatus, UserId,
};
use tokio::sync::{broadcast, oneshot};

use super::SessionManager;
use super::actor::Request;
use super::remote_children::Asked;

/// How long a bot waits for the hub and the agent's machine to take a prompt.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// Posts the bots have not read yet, at most.
pub(super) const POSTS: usize = 256;

impl SessionManager {
    /// Whether this host is linked to a hub, whose people's bot messages go to their personal
    /// agents.
    pub fn has_hub(&self) -> bool {
        self.remote_children().reach().0.is_some()
    }

    /// The person on this host's hub that `user_id`, a user here, is; `None` for a user known
    /// here only, not by passkey.
    pub fn person_on_hub(&self, user_id: &UserId) -> Option<PersonId> {
        self.hub_work()
            .and_then(|work| work.auth().person_of(user_id))
    }

    /// Sends `prompt` to its person's agent through the hub: whether it waits behind a running
    /// turn, or why no agent took it, for the person.
    pub async fn prompt_agent(&self, prompt: AgentPrompt) -> Result<bool, String> {
        let message = |request_id| {
            HostMessage::AgentPrompt(AgentPrompt {
                request_id,
                ..prompt.clone()
            })
        };
        self.ask_agent(message).await
    }

    /// Stops the running turn of `person`'s agent through the hub; why not, for the person.
    pub async fn stop_agent(&self, person: PersonId) -> Result<(), String> {
        let message = |request_id| {
            HostMessage::AgentStop(AgentStop {
                request_id,
                person: person.clone(),
                session_id: None,
            })
        };
        self.ask_agent(message).await.map(|_| ())
    }

    /// Sends the hub the message `message` makes of a request id, for a person's agent, and
    /// waits for its result: whether a prompt waits behind a running turn, or why no agent
    /// took it.
    async fn ask_agent(&self, message: impl FnOnce(u64) -> HostMessage) -> Result<bool, String> {
        let unreachable = || {
            "This bot's machine cannot reach its hub now, so your personal agent cannot be \
                reached: try again in a minute."
                .to_owned()
        };
        let (answer, answered) = oneshot::channel();
        if !self.remote_children().ask(message, Asked::Prompt(answer)) {
            return Err(unreachable());
        }
        match tokio::time::timeout(PROMPT_TIMEOUT, answered).await {
            Ok(Ok(AgentPromptOutcome::Delivered { queued, .. })) => Ok(queued),
            Ok(Ok(AgentPromptOutcome::Refused { message })) => Err(message),
            Ok(Err(_)) => Err(unreachable()),
            Err(_) => Err(
                "This bot's hub did not answer: it may run a herder too old to reach personal \
                 agents, so update it."
                    .to_owned(),
            ),
        }
    }

    /// What the personal agents say in this host's bots' threads, from now on.
    pub fn agent_posts(&self) -> broadcast::Receiver<AgentPost> {
        self.remote_children().posts()
    }

    /// Takes one of the hub's messages about bots and personal agents. A delivery happens in
    /// the background; its result goes out when ready.
    pub(crate) async fn bot_agent_message(&self, message: HubMessage) {
        let remote = self.remote_children();
        match message {
            HubMessage::AgentPromptResult(result) => {
                if let Some(Asked::Prompt(answer)) = remote.answered(result.request_id) {
                    let _ = answer.send(result.outcome);
                }
            }
            HubMessage::AgentPost(post) => remote.post(post),
            HubMessage::AgentStop(stop) => {
                let manager = self.clone();
                tokio::spawn(async move {
                    let request_id = stop.request_id;
                    let outcome = manager.take_agent_stop(stop).await;
                    manager
                        .remote_children()
                        .send(HostMessage::AgentPromptResult(AgentPromptResult {
                            request_id,
                            outcome,
                        }));
                });
            }
            HubMessage::AgentPrompt(prompt) => {
                let manager = self.clone();
                tokio::spawn(async move {
                    let request_id = prompt.request_id;
                    let outcome = manager.take_agent_prompt(prompt).await;
                    manager
                        .remote_children()
                        .send(HostMessage::AgentPromptResult(AgentPromptResult {
                            request_id,
                            outcome,
                        }));
                });
            }
            _ => {}
        }
    }

    /// `person`'s live agent here, `session_id`, as the person with their role here; else why
    /// not, for the person.
    async fn agent_here(
        &self,
        person: &PersonId,
        session_id: Option<&SessionId>,
    ) -> Result<(UserId, Role, herder_store::Session), String> {
        // A person is their own user here.
        let user_id = UserId::new(person.as_str());
        let Some(role) = self.hub_work().and_then(|work| work.auth().role(&user_id)) else {
            return Err(
                "You are not on the machine your personal agent runs on: an owner adds \
                 you there in the herder app."
                    .to_owned(),
            );
        };
        let agent = match session_id {
            Some(session_id) => self.inner.journal.session(session_id.clone()).await,
            None => Ok(None),
        };
        match agent {
            Ok(Some(session)) if session.personal_agent.as_ref() == Some(person) => {
                Ok((user_id, role, session))
            }
            Ok(_) => Err(
                "Your personal agent moved: the hub starts it again in a moment. Try \
                 again then."
                    .to_owned(),
            ),
            Err(err) => Err(format!("Your personal agent's machine failed: {err:#}")),
        }
    }

    /// Runs `command` for the person `user_id`, with `role`; why not, for the person.
    async fn as_person(
        &self,
        user_id: UserId,
        role: Role,
        command: CommandBody,
    ) -> Result<(), herder_protocol::ErrorInfo> {
        crate::auth::authorize(role, &command)?;
        self.handle(user_id, command).await.map(|_| ())
    }

    /// Sends `prompt` to its person's agent here, as the person with their role here: as the
    /// answer to the agent's question it names while that is open, else as a prompt.
    async fn take_agent_prompt(&self, prompt: AgentPrompt) -> AgentPromptOutcome {
        let refuse = |message: String| AgentPromptOutcome::Refused { message };
        let (user_id, role, session) = match self
            .agent_here(&prompt.person, prompt.session_id.as_ref())
            .await
        {
            Ok(agent) => agent,
            Err(message) => return refuse(message),
        };
        if let Some(question_id) = prompt.question_id {
            let answer = CommandBody::AnswerQuestion {
                session_id: session.session_id.clone(),
                question_id,
                answer: Answer::Text {
                    text: prompt.text.clone(),
                },
                images: prompt.images.clone(),
                files: prompt.files.clone(),
            };
            // A question answered meanwhile, such as in the app, makes it a prompt.
            if self.as_person(user_id.clone(), role, answer).await.is_ok() {
                return AgentPromptOutcome::Delivered {
                    queued: false,
                    answered: true,
                };
            }
        }
        let queued = matches!(
            session.status,
            SessionStatus::Running | SessionStatus::WaitingForCapacity | SessionStatus::NeedsYou
        );
        // Authorized as the person's own prompt to the session would be.
        let command = CommandBody::SendPrompt {
            session_id: session.session_id.clone(),
            text: String::new(),
            images: Vec::new(),
            files: Vec::new(),
        };
        if let Err(error) = crate::auth::authorize(role, &command) {
            return refuse(error.message);
        }
        // Queued under the hub's id, which the prompt's item carries: the hub finds its turn
        // by it.
        let request = Request::SendPrompt {
            text: prompt.text,
            images: prompt.images,
            files: prompt.files,
            queued: None,
            prompt_id: prompt.prompt_id,
        };
        match self.send(session.session_id, Some(user_id), request).await {
            Ok(_) => AgentPromptOutcome::Delivered {
                queued,
                answered: false,
            },
            Err(error) => refuse(format!(
                "Your personal agent did not take it: {}",
                error.message
            )),
        }
    }

    /// Stops the running turn of the person's agent here, as the person with their role here.
    async fn take_agent_stop(&self, stop: AgentStop) -> AgentPromptOutcome {
        let refuse = |message: String| AgentPromptOutcome::Refused { message };
        let (user_id, role, session) = match self
            .agent_here(&stop.person, stop.session_id.as_ref())
            .await
        {
            Ok(agent) => agent,
            Err(message) => return refuse(message),
        };
        if !matches!(
            session.status,
            SessionStatus::Running | SessionStatus::WaitingForCapacity | SessionStatus::NeedsYou
        ) {
            return refuse("Your personal agent is not working on anything.".to_owned());
        }
        let command = CommandBody::Interrupt {
            session_id: session.session_id,
        };
        match self.as_person(user_id, role, command).await {
            Ok(()) => AgentPromptOutcome::Delivered {
                queued: false,
                answered: false,
            },
            Err(error) => refuse(format!(
                "Your personal agent did not stop: {}",
                error.message
            )),
        }
    }
}
