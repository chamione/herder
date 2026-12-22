//! The signed-in person's personal agent (`docs/specs/personal-agent.md`): pinned at the top
//! of the session list under its name, its hidden helpers left out of the list and shown as
//! helper cards in its transcript, and `/agent`, `/helper` and `/promote`. Owners turn the
//! hub's Personal agent integration on or off with `/agent on` and `/agent off`; it runs on the
//! machines marked 24/7, which the machines panel marks (`c`).
//!
//! The agent's session is the newest live one a machine lists as the person's agent
//! (`SessionHead::personal_agent` equal to the machine's `person_id`), else the one the hub
//! says it runs in. Its name and why none runs come from the hub, with `get_personal_agent`:
//! asked when the hub connects, and again whenever the listed agent session changes.

use std::collections::HashSet;

use herder_client_core::ConnectionState;
use herder_protocol::{
    CommandBody, CommandResult, HostId, PersonalAgent, Role, SessionId, SessionStatus,
};

use crate::app::{App, Effect, Focus};
use crate::compose::{Act, Origin};
use crate::session::SessionKey;

/// What the TUI knows of the person's agent on their hub.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Agent {
    /// The hub asked.
    pub hub: Option<HostId>,
    /// Its latest answer.
    pub agent: Option<PersonalAgent>,
    /// The agent session listed when it was last asked, so a change asks again.
    pub asked_with: Option<Option<SessionId>>,
}

/// A personal agent command to the hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    /// `get_personal_agent`.
    Get,
    /// A change: the name or the hub's defaults, said back once it lands.
    Set,
}

impl App {
    /// The connected hub the person's agent lives on, with the person this device is there.
    fn agent_hub(&self) -> Option<&herder_client_core::Machine> {
        self.machines.iter().find(|machine| {
            !machine.hosts.is_empty()
                && machine.person_id.is_some()
                && machine.connection == ConnectionState::Connected
        })
    }

    /// The person's agent's session, as listed here: the newest live session a machine marks
    /// as the person's agent, else the one the hub says it runs in.
    pub(crate) fn agent_key(&self) -> Option<SessionKey> {
        let running = self
            .agent
            .agent
            .as_ref()
            .and_then(|agent| agent.session.as_ref())
            .map(|session| &session.session_id);
        self.machines
            .iter()
            .flat_map(|machine| {
                machine
                    .sessions
                    .iter()
                    .filter(|head| {
                        let marked = head.personal_agent.is_some()
                            && head.personal_agent == machine.person_id;
                        (marked || Some(&head.session_id) == running)
                            && head.status != SessionStatus::Archived
                    })
                    .map(|head| SessionKey {
                        host_id: machine.host_id.clone(),
                        session_id: head.session_id.clone(),
                    })
            })
            .filter(|key| !self.shadowed(key))
            .max_by(|a, b| a.session_id.cmp(&b.session_id))
    }

    /// The agent's session and its helpers, which the session list leaves out: the agent is
    /// pinned at its top instead.
    pub(crate) fn agent_sessions(&self) -> HashSet<SessionKey> {
        self.agent_key()
            .map(|key| self.subtree(&key).into_iter().collect())
            .unwrap_or_default()
    }

    /// The agent's helpers, oldest first, as its helper cards number them.
    pub(crate) fn helpers(&self) -> Vec<SessionKey> {
        let Some(key) = self.agent_key() else {
            return Vec::new();
        };
        let mut helpers: Vec<SessionKey> = self.children(&key).into_iter().cloned().collect();
        helpers.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        helpers
    }

    /// The agent's name, once the hub said it.
    pub(crate) fn agent_name(&self) -> Option<&str> {
        self.agent.agent.as_ref().map(|agent| agent.name.as_str())
    }

    /// Why no agent runs, from the hub, while none is listed.
    pub(crate) fn agent_waiting(&self) -> Option<&str> {
        self.agent
            .agent
            .as_ref()
            .and_then(|agent| agent.waiting.as_deref())
            .filter(|_| self.agent_key().is_none())
    }

    /// Asks the hub for the person's agent when the hub connects and whenever the listed
    /// agent session changes; forgets it while no hub is connected.
    pub(crate) fn ask_agent(&mut self) -> Vec<Effect> {
        let Some(hub) = self.agent_hub().map(|hub| hub.host_id.clone()) else {
            self.agent = Agent::default();
            return Vec::new();
        };
        if self.agent.hub.as_ref() != Some(&hub) {
            self.agent = Agent {
                hub: Some(hub.clone()),
                ..Agent::default()
            };
        }
        let listed = self.agent_key().map(|key| key.session_id);
        if self.agent.asked_with.as_ref() == Some(&listed) {
            return Vec::new();
        }
        self.agent.asked_with = Some(listed);
        vec![agent_command(hub, CommandBody::GetPersonalAgent, Sent::Get)]
    }

    /// Takes the hub's answer to a personal agent command.
    pub(crate) fn agent_sent(&mut self, sent: Sent, result: Result<CommandResult, String>) {
        match result {
            Ok(CommandResult::PersonalAgent { agent }) => {
                if sent == Sent::Set {
                    self.notice = Some(describe(&agent));
                }
                self.agent.agent = Some(agent);
            }
            Ok(other) => self.notice = Some(format!("unexpected answer {other:?}")),
            Err(error) => self.notice = Some(format!("personal agent: {error}")),
        }
    }

    /// `/agent` and its words: says the agent's name, or changes it, the hub's defaults, or
    /// whether the hub's Personal agent is on.
    pub(crate) fn agent_command(&mut self, line: &str) -> Result<Vec<Effect>, String> {
        let hub = self
            .agent_hub()
            .ok_or("the personal agent lives on a hub: connect to one first")?;
        let (host_id, owner) = (hub.host_id.clone(), hub.role == Some(Role::Owner));
        let rest = line.trim_start_matches('/').trim_start()["agent".len()..].trim();
        let (word, value) = rest.split_once(' ').unwrap_or((rest, ""));
        let value = value.trim();
        let command = match word {
            "" => {
                return match &self.agent.agent {
                    Some(agent) => {
                        self.notice = Some(describe(agent));
                        Ok(Vec::new())
                    }
                    None => Ok(vec![agent_command(
                        host_id,
                        CommandBody::GetPersonalAgent,
                        Sent::Set,
                    )]),
                };
            }
            "name" => CommandBody::SetPersonalAgentName {
                name: (!value.is_empty()).then(|| value.to_owned()),
            },
            "on" | "off" if !owner => {
                return Err("only the hub's owners turn the personal agent on or off".into());
            }
            "on" | "off" => CommandBody::SetPersonalAgentEnabled {
                enabled: word == "on",
            },
            "default" | "prompt" if !owner => {
                return Err("only the hub's owners set its default name and agent prompt".into());
            }
            "default" | "prompt" => {
                let agent = self
                    .agent
                    .agent
                    .as_ref()
                    .ok_or("the hub has not said its defaults yet")?;
                let (default_name, prompt) = match word {
                    "default" if value.is_empty() => return Err(AGENT_USAGE.to_owned()),
                    "default" => (value.to_owned(), agent.prompt.clone()),
                    _ => (agent.default_name.clone(), value.to_owned()),
                };
                CommandBody::SetPersonalAgentDefaults {
                    default_name,
                    prompt,
                }
            }
            _ => return Err(AGENT_USAGE.to_owned()),
        };
        Ok(vec![agent_command(host_id, command, Sent::Set)])
    }

    /// `/helper <n>`: opens the open agent's helper `n`, as its cards number them.
    pub(crate) fn open_helper(&mut self, n: &str) -> Result<Vec<Effect>, String> {
        let key = self.helper(n)?;
        if self.open.as_ref() != Some(&key) {
            self.scroll = Default::default();
            self.chat.reset();
        }
        self.open = Some(key);
        self.focus = Focus::Transcript;
        if !self.asking() {
            self.compose(Act::Write);
        }
        Ok(Vec::new())
    }

    /// `/promote [n]`: makes helper `n`, or the open helper, a visible session of its own.
    pub(crate) fn promote(&mut self, n: Option<&str>) -> Result<Vec<Effect>, String> {
        let key = match n {
            Some(n) => self.helper(n)?,
            None => self
                .open
                .clone()
                .filter(|key| self.helpers().contains(key))
                .ok_or("open a helper of your agent, or say which: /promote <n>")?,
        };
        Ok(vec![Effect::Send {
            host_id: key.host_id.clone(),
            command: CommandBody::PromoteSession {
                session_id: key.session_id.clone(),
            },
            origin: Origin::Session(key),
        }])
    }

    fn helper(&self, n: &str) -> Result<SessionKey, String> {
        let helpers = self.helpers();
        n.parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|at| helpers.get(at).cloned())
            .ok_or_else(|| match helpers.len() {
                0 => "your agent has no helpers".to_owned(),
                count => format!("your agent's helpers are numbered 1 to {count}"),
            })
    }
}

const AGENT_USAGE: &str =
    "usage: /agent [name [<name>] | default <name> | prompt <text> | on | off]";

fn agent_command(hub: HostId, command: CommandBody, sent: Sent) -> Effect {
    Effect::Send {
        host_id: hub,
        command,
        origin: Origin::Agent(sent),
    }
}

/// One line on the agent: whether the hub's Personal agent is off, its name, the hub's
/// default, and why none runs.
fn describe(agent: &PersonalAgent) -> String {
    let mut line = if agent.named {
        format!(
            "your agent is {} (the hub's default is {})",
            agent.name, agent.default_name
        )
    } else {
        format!("your agent is {}, the hub's default name", agent.name)
    };
    if !agent.enabled {
        line.push_str(
            "; the personal agent is off on this hub: an owner turns it on with /agent on",
        );
    } else if let Some(waiting) = &agent.waiting {
        line.push_str(&format!("; waiting: {waiting}"));
    }
    line
}

#[cfg(test)]
mod tests {
    use herder_protocol::{CommandBody, CommandResult, HostId, PersonalAgent, Role, SessionId};

    use super::Sent;
    use crate::app::{Effect, Msg, Row};
    use crate::compose::Origin;
    use crate::fake;

    fn sent(effects: &[Effect]) -> Vec<(HostId, CommandBody)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Send {
                    host_id, command, ..
                } => Some((host_id.clone(), command.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_agent_is_pinned_first_and_its_helpers_are_left_out() {
        let app = fake::personal_agent();
        let rows = app.rows();
        assert_eq!(
            rows.first(),
            Some(&Row::Session {
                key: fake::key("v", "a1"),
                depth: 0
            })
        );
        let listed: Vec<_> = rows.iter().filter_map(Row::session).collect();
        assert!(listed.contains(&&fake::key("v", "s1")));
        assert!(!listed.contains(&&fake::key("v", "h1")));
        assert_eq!(
            listed
                .iter()
                .filter(|key| ***key == fake::key("v", "a1"))
                .count(),
            1
        );
        assert_eq!(app.helpers(), vec![fake::key("v", "h1")]);
    }

    #[test]
    fn the_hub_is_asked_on_connecting_and_when_the_agent_session_changes() {
        let mut app = fake::personal_agent();
        let machines = app.machines.clone();
        // The same list asks nothing more.
        let effects = app.update(Msg::Machines(machines.clone()));
        assert!(sent(&effects).is_empty());
        // The agent moved: a new session marked as the person's.
        let mut moved = machines.clone();
        let mut head = moved[0].sessions[0].clone();
        head.session_id = SessionId::new("a2");
        moved[0].sessions.push(head);
        let effects = app.update(Msg::Machines(moved));
        assert_eq!(
            sent(&effects),
            [(HostId::new("v"), CommandBody::GetPersonalAgent)]
        );
        assert_eq!(app.agent_key(), Some(fake::key("v", "a2")));
        // Without a hub there is no agent.
        let mut daemon = machines;
        daemon[0].hosts.clear();
        app.update(Msg::Machines(daemon));
        assert_eq!(app.agent_name(), None);
    }

    #[test]
    fn agent_names_it_and_an_empty_name_returns_to_the_default() {
        let mut app = fake::personal_agent();
        let effects = app.slash(None, "/agent name  Juno Bean").unwrap();
        assert_eq!(
            sent(&effects),
            [(
                HostId::new("v"),
                CommandBody::SetPersonalAgentName {
                    name: Some("Juno Bean".into())
                }
            )]
        );
        let effects = app.slash(None, "/agent name").unwrap();
        assert_eq!(
            sent(&effects),
            [(
                HostId::new("v"),
                CommandBody::SetPersonalAgentName { name: None }
            )]
        );
        let effects = app
            .slash(None, "/agent prompt Merge when CI is green.")
            .unwrap();
        assert_eq!(
            sent(&effects),
            [(
                HostId::new("v"),
                CommandBody::SetPersonalAgentDefaults {
                    default_name: "Collie".into(),
                    prompt: "Merge when CI is green.".into()
                }
            )]
        );
    }

    #[test]
    fn only_owners_set_the_hubs_defaults() {
        let mut app = fake::personal_agent();
        let mut machines = app.machines.clone();
        machines[0].role = Some(Role::Member);
        app.update(Msg::Machines(machines));
        assert!(app.slash(None, "/agent default Rex").is_err());
        assert!(app.slash(None, "/agent name Rex").is_ok());
    }

    #[test]
    fn owners_turn_the_personal_agent_on_and_off() {
        let mut app = fake::personal_agent();
        let effects = app.slash(None, "/agent off").unwrap();
        assert_eq!(
            sent(&effects),
            [(
                HostId::new("v"),
                CommandBody::SetPersonalAgentEnabled { enabled: false }
            )]
        );
        // The hub answers with the agent, off: `/agent` says so.
        app.update(Msg::Sent {
            origin: Origin::Agent(Sent::Set),
            result: Ok(CommandResult::PersonalAgent {
                agent: PersonalAgent {
                    enabled: false,
                    name: "Juniper".into(),
                    named: true,
                    default_name: "Collie".into(),
                    prompt: String::new(),
                    session: None,
                    waiting: Some("the personal agent is off on this hub".into()),
                },
            }),
        });
        let notice = app.notice.clone().unwrap();
        assert!(
            notice.contains("off on this hub: an owner turns it on with /agent on"),
            "{notice}"
        );
        assert_eq!(
            sent(&app.slash(None, "/agent on").unwrap()),
            [(
                HostId::new("v"),
                CommandBody::SetPersonalAgentEnabled { enabled: true }
            )]
        );
        let mut machines = app.machines.clone();
        machines[0].role = Some(Role::Member);
        app.update(Msg::Machines(machines));
        assert!(app.slash(None, "/agent on").is_err());
    }

    #[test]
    fn a_helper_opens_and_is_promoted_by_its_number() {
        let mut app = fake::personal_agent();
        assert!(app.slash(None, "/helper 2").is_err());
        app.slash(None, "/helper 1").unwrap();
        assert_eq!(app.open, Some(fake::key("v", "h1")));
        let effects = app.slash(None, "/promote").unwrap();
        assert_eq!(
            sent(&effects),
            [(
                HostId::new("v"),
                CommandBody::PromoteSession {
                    session_id: SessionId::new("h1")
                }
            )]
        );
        assert_eq!(sent(&app.slash(None, "/promote 1").unwrap()).len(), 1);
    }

    #[test]
    fn a_saved_name_is_said_back() {
        let mut app = fake::personal_agent();
        app.update(Msg::Sent {
            origin: Origin::Agent(Sent::Set),
            result: Ok(CommandResult::PersonalAgent {
                agent: PersonalAgent {
                    enabled: true,
                    name: "Collie".into(),
                    named: false,
                    default_name: "Collie".into(),
                    prompt: String::new(),
                    session: None,
                    waiting: None,
                },
            }),
        });
        assert_eq!(app.agent_name(), Some("Collie"));
        assert_eq!(
            app.notice.as_deref(),
            Some("your agent is Collie, the hub's default name")
        );
    }

    #[test]
    fn while_no_agent_runs_the_pinned_row_says_why() {
        let mut app = fake::personal_agent();
        let mut machines = app.machines.clone();
        machines[0]
            .sessions
            .retain(|head| head.personal_agent.is_none());
        app.update(Msg::Machines(machines));
        app.update(Msg::Sent {
            origin: Origin::Agent(Sent::Get),
            result: Ok(CommandResult::PersonalAgent {
                agent: PersonalAgent {
                    enabled: true,
                    name: "Juniper".into(),
                    named: true,
                    default_name: "Collie".into(),
                    prompt: String::new(),
                    session: None,
                    waiting: Some("no machine marked 24/7 is online".into()),
                },
            }),
        });
        assert_eq!(app.rows().first(), Some(&Row::Agent));
        assert_eq!(
            app.agent_waiting(),
            Some("no machine marked 24/7 is online")
        );
    }
}
