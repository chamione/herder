//! A person's personal agent on this machine (`docs/specs/personal-agent.md`): the chat session
//! the hub starts here as the person ([`SessionManager::start_agent`]), marked as their agent,
//! what it is told ([`SessionManager::agent_brief`]), and its own tools: its ledger and its
//! person's memory on the hub, its past conversation, and starting and promoting its person's
//! visible sessions.
//!
//! The agent's CLI runs read-only: it never edits code nor runs a shell. Its herder tools act
//! with its person's authority, capped by `[hub_work] max_permission`
//! ([`SessionManager::authority`]), as a session its person prompted would.

use std::time::Duration;

use herder_protocol::{
    CommandBody, CommandResult, ErrorInfo, EventBody, FactId, ItemBody, LedgerEntrySpec,
    LedgerSession, LedgerStatus, PermissionMode, PersonId, PersonalAgentCommandBody,
    PersonalAgentStart, PersonalFact, PlacementSpec, PlacementState, ScheduleCommandBody,
    SessionId, UserId,
};
use herder_store::Session;
use herder_tasktools::{
    ErrorCode, HistoryMatch, LedgerAction, LedgerInput, LedgerOutput, MemoryAction, MemoryInput,
    MemoryOutput, PromoteInput, SearchHistoryInput, SearchHistoryOutput, StartSessionInput,
    StartSessionOutput, ToolError,
};

use super::hub_work::HubWork;
use super::tasks::tool_error;
use super::{CreateRequest, SessionManager};
use crate::hub::personal_agent::one_line;
use crate::hub::schedules::cap_permission;

/// How long `start_session` waits for the hub to place a session on another machine.
const PLACING: Duration = Duration::from_secs(60);

/// How many matches `search_history` returns unless asked for another number.
const MATCHES: u32 = 20;

/// How much of a message `search_history` returns.
const MATCH_CHARS: usize = 1000;

/// What every personal agent is told, after herder's own instructions and before its name and
/// its hub's agent prompt.
const RULES: &str = "You are your person's personal agent in herder: the one they talk to \
about all their work, on every machine of their hub. You run the work end to end, on your \
own nearly all the time.

- Ask your person only about *what* they get: scope, product behaviour, UX trade-offs. *How* \
the work is done is yours to decide: the approach, retries, merging, deploying. When a \
session you run asks a question or an approval, answer it yourself unless it is about what \
they get.
- Never edit code, run builds or read build output yourself: your CLI is read-only. Sessions \
do the work.
- Big work gets its own visible session, with `start_session`: it touches more than one crate \
or app, needs design choices, likely needs more than one PR, or will take more than about 30 \
minutes; or your person asked for its own session. Small work runs in a hidden helper: \
`spawn` with the `project_id` it works on. `promote` a helper whose work grew big, or when \
your person asks to see it.
- Work with the top of each tree: message a session's parent, never a child another session \
runs, so no session gets orders from two bosses.
- Your `ledger` is your working state: one entry per piece of work. Keep it current as things \
happen, and read it before you act. You watch every session an active or blocked entry \
names, and your helpers: herder sends you a note when a turn of theirs ends, when one asks \
something, and when your person writes to one directly; update the ledger from it.
- Write what you learn about your person to `memory` the moment you learn it (preferences, \
how they like things done), and say so in one line: \"noted: …\". \"remember …\" and \
\"forget …\" from them change it. Decisions about a product go in its repository, through \
the session doing the work, not in your memory.
- `search_history` finds what was said before your context was compacted.
- Message your person on your own only when work finishes (merged, deployed), is blocked, or \
needs their decision. Everything else goes into the ledger quietly. Scheduled jobs you create \
report their runs to you.
- Your person also writes to you from Slack or Telegram: the same conversation. What you answer \
a note from herder with is posted to the chat thread the work was started from, so when your \
person need hear nothing of a note, answer it with only `(quiet)`.";

impl SessionManager {
    /// Starts the personal agent the hub placed here: a chat session created as its person,
    /// marked as their agent, read-only, sent the hub's `prompt` as the person.
    pub(crate) async fn start_agent(
        &self,
        work: &HubWork,
        start: PersonalAgentStart,
    ) -> Result<SessionId, String> {
        let PersonalAgentStart {
            person_id, prompt, ..
        } = start;
        // A person is their own user here.
        let by = UserId::new(person_id.as_str());
        work.auth()
            .role(&by)
            .ok_or("this machine does not have the person on it")?;
        let account_id = self
            .pick_account(None, None, None)
            .map_err(|err| err.message)?;
        let request = CreateRequest {
            repo: String::new(),
            branch: None,
            account_id,
            model: None,
            permission_mode: PermissionMode::ReadOnly,
            parent: None,
            task: None,
            failover_pin: None,
            chat: true,
            origin: None,
            remote: None,
            personal_agent: Some(person_id),
            schedule_run: None,
        };
        let (session_id, _) = self
            .create_session(Some(by.clone()), request)
            .await
            .map_err(|err| err.message)?;
        self.handle(
            by,
            CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text: prompt,
                images: Vec::new(),
                files: Vec::new(),
            },
        )
        .await
        .map_err(|err| format!("the agent started, but not its prompt: {}", err.message))?;
        Ok(session_id)
    }

    /// What `caller` is told when it is a personal agent: [`RULES`], its name, and its hub's
    /// agent prompt; `None` for any other session.
    pub(crate) async fn agent_brief(&self, caller: &SessionId) -> Option<String> {
        let session = self.inner.journal.session(caller.clone()).await.ok()??;
        let person = session.personal_agent?;
        let agent = self
            .agent_command(caller, &person, PersonalAgentCommandBody::GetPersonalAgent)
            .await;
        let (name, prompt) = match agent {
            Ok(CommandResult::PersonalAgent { agent }) => (agent.name, agent.prompt),
            _ => (
                herder_protocol::DEFAULT_AGENT_NAME.to_owned(),
                String::new(),
            ),
        };
        Some(brief(&name, &prompt))
    }

    /// The highest permission mode `session` acts with through herder: a personal agent its
    /// person's, as far as this machine's `[hub_work] max_permission` allows, though its own
    /// CLI is read-only; any other session its own mode.
    pub(super) fn authority(&self, session: &Session) -> PermissionMode {
        match &session.personal_agent {
            Some(_) => self
                .hub_work()
                .map_or(PermissionMode::Ask, |work| work.max_permission()),
            None => session.permission_mode,
        }
    }

    /// The person `caller` is the personal agent of; refused for any other session.
    async fn agent_person(&self, caller: &SessionId) -> Result<(Session, PersonId), ToolError> {
        let session = self.caller(caller).await?;
        match session.personal_agent.clone() {
            Some(person) => Ok((session, person)),
            None => Err(ToolError::new(
                ErrorCode::NotAllowed,
                "only a personal agent has a ledger and memory",
            )),
        }
    }

    /// Runs `command` on the hub for `person`, whose agent `caller` is.
    async fn agent_command(
        &self,
        caller: &SessionId,
        person: &PersonId,
        command: PersonalAgentCommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let control = self.control().map_err(|error| ErrorInfo {
            code: herder_protocol::ErrorCode::Unsupported,
            message: error.message,
        })?;
        control
            .personal_agent(caller.clone(), UserId::new(person.as_str()), command)
            .await
    }

    /// `ledger`, from `caller`'s agent.
    pub(super) async fn ledger(
        &self,
        caller: SessionId,
        input: LedgerInput,
    ) -> Result<LedgerOutput, ToolError> {
        let (_, person) = self.agent_person(&caller).await?;
        let run = |command| self.agent_command(&caller, &person, command);
        let entry_id = match input.action {
            LedgerAction::List => None,
            LedgerAction::Put => {
                let entry = input.entry.ok_or_else(|| {
                    invalid("`put` takes the whole `entry`; `list` shows the ledger")
                })?;
                let kept = run(PersonalAgentCommandBody::PutLedgerEntry {
                    entry_id: input.entry_id,
                    entry,
                })
                .await
                .map_err(tool_error)?;
                match kept {
                    CommandResult::LedgerEntry { entry } => Some(entry.entry_id),
                    _ => return Err(unexpected("put_ledger_entry")),
                }
            }
            LedgerAction::Delete => {
                let entry_id = input.entry_id.ok_or_else(|| {
                    invalid("`delete` takes the `entry_id`; `list` shows the ledger")
                })?;
                run(PersonalAgentCommandBody::DeleteLedgerEntry { entry_id })
                    .await
                    .map_err(tool_error)?;
                None
            }
        };
        match run(PersonalAgentCommandBody::ListLedger)
            .await
            .map_err(tool_error)?
        {
            CommandResult::Ledger { entries } => Ok(LedgerOutput { entry_id, entries }),
            _ => Err(unexpected("list_ledger")),
        }
    }

    /// `memory`, from `caller`'s agent.
    pub(super) async fn memory(
        &self,
        caller: SessionId,
        input: MemoryInput,
    ) -> Result<MemoryOutput, ToolError> {
        let (_, person) = self.agent_person(&caller).await?;
        let command = match input.action {
            MemoryAction::List => PersonalAgentCommandBody::GetPersonalMemory,
            MemoryAction::Remember => PersonalAgentCommandBody::SetPersonalFact {
                fact_id: input.fact_id.clone(),
                text: input
                    .text
                    .clone()
                    .ok_or_else(|| invalid("`remember` takes the fact's `text`"))?,
            },
            MemoryAction::Forget => PersonalAgentCommandBody::DeletePersonalFact {
                fact_id: input
                    .fact_id
                    .clone()
                    .ok_or_else(|| invalid("`forget` takes the `fact_id`; `list` shows them"))?,
            },
        };
        let CommandResult::PersonalMemory { facts } = self
            .agent_command(&caller, &person, command)
            .await
            .map_err(tool_error)?
        else {
            return Err(unexpected("get_personal_memory"));
        };
        let fact_id = match input.action {
            MemoryAction::Remember => input
                .fact_id
                .or_else(|| remembered(&facts, input.text.as_deref().unwrap_or_default())),
            _ => None,
        };
        Ok(MemoryOutput { fact_id, facts })
    }

    /// `search_history`, from `caller`'s agent: its person's agent sessions on this machine.
    pub(super) async fn search_history(
        &self,
        caller: SessionId,
        input: SearchHistoryInput,
    ) -> Result<SearchHistoryOutput, ToolError> {
        let (_, person) = self.agent_person(&caller).await?;
        let words: Vec<String> = input
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        if words.is_empty() {
            return Err(invalid("`query` needs at least one word"));
        }
        let limit = input.limit.unwrap_or(MATCHES).clamp(1, 100) as usize;
        let journal = &self.inner.journal;
        let sessions = journal
            .sessions()
            .await
            .map_err(|err| internal(format!("{err:#}")))?;
        let mut matches = Vec::new();
        for session in sessions {
            if session.personal_agent.as_ref() != Some(&person) {
                continue;
            }
            let events = journal
                .all(session.session_id.clone())
                .await
                .map_err(|err| internal(format!("{err:#}")))?;
            for event in events {
                let EventBody::ItemAdded { item } = event.body else {
                    continue;
                };
                if item.parent_call_id.is_some() {
                    continue;
                }
                let (who, text) = match item.body {
                    ItemBody::UserMessage { text, .. }
                        if event.by.is_some() && item.agent_message.is_none() =>
                    {
                        ("person", text)
                    }
                    ItemBody::UserMessage { text, .. } => ("note", text),
                    ItemBody::AssistantMessage { text } => ("you", text),
                    _ => continue,
                };
                let lower = text.to_lowercase();
                if words.iter().all(|word| lower.contains(word.as_str())) {
                    matches.push(HistoryMatch {
                        session_id: session.session_id.clone(),
                        at: event.at,
                        who: who.to_owned(),
                        text: cut(&text, MATCH_CHARS),
                    });
                }
            }
        }
        matches.sort_by_key(|found| std::cmp::Reverse(found.at));
        matches.truncate(limit);
        Ok(SearchHistoryOutput { matches })
    }

    /// `start_session`, from `caller`'s agent: a visible session of its person's, here when
    /// this machine has the project, else where the hub places it; then its ledger entry.
    pub(super) async fn start_session(
        &self,
        caller: SessionId,
        input: StartSessionInput,
    ) -> Result<StartSessionOutput, ToolError> {
        let (agent, person) = self.agent_person(&caller).await?;
        let control = self.control()?;
        let user = UserId::new(person.as_str());
        let authority = self.authority(&agent);
        let here = self
            .project_list()
            .into_iter()
            .find(|project| project.project_id == input.project_id);
        let (session_id, host_id) = match here {
            Some(project) => {
                let mode = input
                    .permission_mode
                    .or(project.default_permission_mode)
                    .unwrap_or(PermissionMode::Ask);
                let create = CommandBody::CreateSession {
                    repo: None,
                    project_id: Some(input.project_id.clone()),
                    chat: false,
                    branch: None,
                    account_id: None,
                    provider: input.provider.clone(),
                    model: input.model.clone(),
                    permission_mode: Some(cap_permission(mode, authority)),
                    failover_pin: None,
                };
                let created = control
                    .command(caller.clone(), user.clone(), create)
                    .await
                    .map_err(tool_error)?;
                let CommandResult::SessionCreated { session_id } = created else {
                    return Err(unexpected("create_session"));
                };
                control
                    .command(
                        caller.clone(),
                        user.clone(),
                        CommandBody::SendPrompt {
                            session_id: session_id.clone(),
                            text: input.prompt.clone(),
                            images: Vec::new(),
                            files: Vec::new(),
                        },
                    )
                    .await
                    .map_err(tool_error)?;
                (session_id, self.host_id()?)
            }
            None => self.place(&caller, &user, input.clone(), authority).await?,
        };
        let entry_id = self
            .watch(&caller, &person, &session_id, &host_id, input.goal)
            .await?;
        Ok(StartSessionOutput {
            session_id,
            host_id,
            entry_id,
        })
    }

    /// Places `input` on the best machine through the hub, and waits for its session.
    async fn place(
        &self,
        caller: &SessionId,
        user: &UserId,
        input: StartSessionInput,
        authority: PermissionMode,
    ) -> Result<(SessionId, herder_protocol::HostId), ToolError> {
        let control = self.control()?;
        let provider = input.provider.ok_or_else(|| {
            ToolError::new(
                ErrorCode::NotAllowed,
                format!(
                    "this machine has no clone of {}, so the hub places the session on another \
                     machine: pass its `provider`",
                    input.project_id
                ),
            )
        })?;
        let spec = PlacementSpec {
            project_id: input.project_id,
            provider,
            model: input.model,
            permission_mode: Some(cap_permission(
                input.permission_mode.unwrap_or(authority),
                authority,
            )),
            needs: Vec::new(),
            prompt: Some(input.prompt),
            images: Vec::new(),
            files: Vec::new(),
        };
        let placed = control
            .schedule(
                caller.clone(),
                user.clone(),
                ScheduleCommandBody::PlaceSession { spec },
            )
            .await
            .map_err(tool_error)?;
        let CommandResult::Placement { placement } = placed else {
            return Err(unexpected("place_session"));
        };
        let deadline = tokio::time::Instant::now() + PLACING;
        let mut state = placement.state;
        loop {
            match state {
                PlacementState::Placed {
                    host_id,
                    session_id,
                } => return Ok((session_id, host_id)),
                PlacementState::Waiting { message, .. }
                    if tokio::time::Instant::now() >= deadline =>
                {
                    return Err(ToolError::new(
                        ErrorCode::NotAllowed,
                        format!("waiting: {message}; tell your person"),
                    ));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Err(ToolError::new(
                        ErrorCode::Internal,
                        "the hub has not placed the session yet; `overview` shows it once it \
                         starts",
                    ));
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let listed = control
                .schedule(
                    caller.clone(),
                    user.clone(),
                    ScheduleCommandBody::ListPlacements,
                )
                .await
                .map_err(tool_error)?;
            let CommandResult::Placements { placements } = listed else {
                return Err(unexpected("list_placements"));
            };
            state = placements
                .into_iter()
                .find(|listed| listed.placement_id == placement.placement_id)
                .map(|listed| listed.state)
                .ok_or_else(|| internal("the hub no longer lists the placement"))?;
        }
    }

    /// `promote`, from `caller`'s agent: its helper becomes a visible session of its person's,
    /// watched through a new ledger entry.
    pub(super) async fn promote(
        &self,
        caller: SessionId,
        input: PromoteInput,
    ) -> Result<StartSessionOutput, ToolError> {
        let (_, person) = self.agent_person(&caller).await?;
        let child = self.child(&caller, &input.child).await?;
        let control = self.control()?;
        control
            .command(
                caller.clone(),
                UserId::new(person.as_str()),
                CommandBody::PromoteSession {
                    session_id: input.child.clone(),
                },
            )
            .await
            .map_err(tool_error)?;
        let goal = input
            .goal
            .or(child.task)
            .or(child.title)
            .unwrap_or_else(|| "Promoted helper".to_owned());
        let host_id = self.host_id()?;
        let entry_id = self
            .watch(&caller, &person, &input.child, &host_id, goal)
            .await?;
        Ok(StartSessionOutput {
            session_id: input.child,
            host_id,
            entry_id,
        })
    }

    /// Adds the active ledger entry that makes `caller`, the agent, watch `session_id`.
    async fn watch(
        &self,
        caller: &SessionId,
        person: &PersonId,
        session_id: &SessionId,
        host_id: &herder_protocol::HostId,
        goal: String,
    ) -> Result<herder_protocol::LedgerEntryId, ToolError> {
        let entry = LedgerEntrySpec {
            goal,
            session: Some(LedgerSession {
                session_id: session_id.clone(),
                host_id: host_id.clone(),
            }),
            status: LedgerStatus::Active,
            decisions: Vec::new(),
            prs: Vec::new(),
            open_questions: Vec::new(),
        };
        let kept = self
            .agent_command(
                caller,
                person,
                PersonalAgentCommandBody::PutLedgerEntry {
                    entry_id: None,
                    entry,
                },
            )
            .await
            .map_err(|error| {
                let mut error = tool_error(error);
                error.message = format!(
                    "session {session_id} runs, but its ledger entry was not kept: {}",
                    error.message
                );
                error
            })?;
        match kept {
            CommandResult::LedgerEntry { entry } => Ok(entry.entry_id),
            _ => Err(unexpected("put_ledger_entry")),
        }
    }

    /// This machine, as its hub knows it.
    fn host_id(&self) -> Result<herder_protocol::HostId, ToolError> {
        self.remote_children().reach().0.ok_or_else(|| {
            ToolError::new(
                ErrorCode::NotAllowed,
                "this machine has no hub, which keeps the ledger",
            )
        })
    }
}

/// What a personal agent named `name` is told, with its hub's agent `prompt`.
fn brief(name: &str, prompt: &str) -> String {
    let mut brief = format!("{RULES}\n\nYour name is {name}.");
    if !prompt.trim().is_empty() {
        brief.push_str("\n\nYour hub's owners ask every personal agent on it:\n\n");
        brief.push_str(prompt.trim());
    }
    brief
}

/// `text`, cut to about `chars` characters.
fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// The fact `remember` kept for `text`: the last one with its text, on one line as the hub
/// keeps it.
fn remembered(facts: &[PersonalFact], text: &str) -> Option<FactId> {
    let text = one_line(text);
    facts
        .iter()
        .rev()
        .find(|fact| fact.text == text)
        .map(|fact| fact.id.clone())
}

fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorCode::InvalidArguments, message)
}

fn internal(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::Internal, message)
}

fn unexpected(command: &str) -> ToolError {
    internal(format!("the hub answered `{command}` with something else"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_say_how_to_keep_a_note_out_of_the_chats() {
        assert!(RULES.contains(&format!("`{}`", crate::hub::personal_agents::QUIET)));
    }

    #[test]
    fn the_brief_names_the_agent_and_adds_the_hubs_prompt() {
        let plain = brief("Collie", "");
        assert!(plain.starts_with(RULES));
        assert!(plain.ends_with("Your name is Collie."));
        let asked = brief("Rex", "Reply in Lithuanian.\n");
        assert!(asked.ends_with("ask every personal agent on it:\n\nReply in Lithuanian."));
    }

    #[test]
    fn a_remembered_fact_is_found_by_its_text_on_one_line() {
        let fact = |id: &str, text: &str| PersonalFact {
            id: FactId::new(id),
            text: text.to_owned(),
            learned_at: jiff::Timestamp::UNIX_EPOCH,
        };
        let facts = [
            fact("old", "Prefers squash merges"),
            fact("other", "Lives in Vilnius"),
            fact("new", "Prefers squash merges"),
        ];
        assert_eq!(
            remembered(&facts, "  Prefers  squash\nmerges "),
            Some(FactId::new("new"))
        );
        assert_eq!(remembered(&facts, "Prefers rebase"), None);
    }

    #[test]
    fn a_long_match_is_cut() {
        assert_eq!(cut("ąčę", 2), "ąč…");
        assert_eq!(cut("abc", 3), "abc");
    }
}
