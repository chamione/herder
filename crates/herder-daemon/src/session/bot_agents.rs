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
//! here: a person not on this host, or a session that is not their live agent, is refused.

use std::time::Duration;

use herder_protocol::{
    AgentPost, AgentPrompt, AgentPromptOutcome, AgentPromptResult, CommandBody, HostMessage,
    HubMessage, PersonId, SessionStatus, UserId,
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
        let unreachable = || {
            "This bot's machine cannot reach its hub now, so your personal agent cannot be \
                reached: try again in a minute."
                .to_owned()
        };
        let (answer, answered) = oneshot::channel();
        let message = |request_id| {
            HostMessage::AgentPrompt(AgentPrompt {
                request_id,
                ..prompt.clone()
            })
        };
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

    /// Sends `prompt` to its person's agent here, as the person with their role here.
    async fn take_agent_prompt(&self, prompt: AgentPrompt) -> AgentPromptOutcome {
        let refuse = |message: &str| AgentPromptOutcome::Refused {
            message: message.to_owned(),
        };
        // A person is their own user here.
        let user_id = UserId::new(prompt.person.as_str());
        let Some(role) = self.hub_work().and_then(|work| work.auth().role(&user_id)) else {
            return refuse(
                "You are not on the machine your personal agent runs on: an owner adds you \
                 there in the herder app.",
            );
        };
        let agent = match &prompt.session_id {
            Some(session_id) => self.inner.journal.session(session_id.clone()).await,
            None => Ok(None),
        };
        let session = match agent {
            Ok(Some(session)) if session.personal_agent.as_ref() == Some(&prompt.person) => session,
            Ok(_) => {
                return refuse(
                    "Your personal agent moved: the hub starts it again in a moment. Try again \
                     then.",
                );
            }
            Err(err) => return refuse(&format!("Your personal agent's machine failed: {err:#}")),
        };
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
            return refuse(&error.message);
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
            Err(error) => refuse(&format!(
                "Your personal agent did not take it: {}",
                error.message
            )),
        }
    }
}
