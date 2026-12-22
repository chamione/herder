//! The personal agent commands on the hub (`docs/specs/personal-agent.md`, Decided in P39.5):
//! each person's agent name, ledger and memory, and the hub's default name and agent prompt.
//!
//! Every command acts for the person who sent it, from their own client or carried by one of
//! their hosts ([`super::personal_agent_commands`]), and touches only that person's state: the
//! store looks every entry and fact up within the person's own. Only owners set the defaults
//! and turn the Personal agent integration on or off, which [`crate::auth::authorize`] checks
//! before a command gets here.

use std::sync::{Arc, Mutex};

use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, ErrorInfo, FactId, LedgerEntry, LedgerEntryId,
    LedgerEntrySpec, MAX_AGENT_NAME_CHARS, MAX_AGENT_PROMPT_BYTES, MAX_LEDGER_ENTRIES,
    MAX_LEDGER_ENTRY_BYTES, MAX_PERSONAL_FACT_CHARS, MAX_PERSONAL_FACTS, PersonId, PersonalAgent,
    PersonalAgentCommand, PersonalAgentCommandResult, PersonalAgentOutcome, PersonalFact,
    Timestamp, UserId,
};
use tracing::warn;

use super::store::Result;
use super::{HubStore, Shared, blocking};
use crate::bots::memory::looks_secret;

/// The hub's answer to `command` from a host whose latest facts name `owners` as its owners:
/// the person's agent acting for them, authorized as their own client would be
/// ([`super::schedule_commands::authorize_carried`]).
pub(super) async fn answer(
    shared: &Shared,
    owners: &[PersonId],
    command: PersonalAgentCommand,
) -> PersonalAgentCommandResult {
    let PersonalAgentCommand {
        request_id,
        person,
        command,
    } = command;
    let command = CommandBody::from(command);
    let result = match super::schedule_commands::authorize_carried(
        shared,
        owners,
        &person,
        &command,
        "personal agent commands",
    ) {
        Ok(user_id) => shared.fleet.personal_agent_command(&user_id, command).await,
        Err(error) => Err(error),
    };
    let outcome = match result {
        Ok(result) => PersonalAgentOutcome::from_result(result).unwrap_or_else(|| {
            PersonalAgentOutcome::Rejected {
                error: ErrorInfo {
                    code: ErrorCode::Internal,
                    message: "the hub answered a personal agent command with something else".into(),
                },
            }
        }),
        Err(error) => PersonalAgentOutcome::Rejected { error },
    };
    PersonalAgentCommandResult {
        request_id,
        outcome,
    }
}

/// Applies a personal agent command for `person`, who sent it or whose host carried it.
pub(super) async fn command(
    store: &Arc<Mutex<HubStore>>,
    person: &UserId,
    command: CommandBody,
) -> std::result::Result<CommandResult, ErrorInfo> {
    let person = person.clone();
    let now = Timestamp::now();
    match command {
        CommandBody::GetPersonalAgent => {
            run(store, move |store| {
                Ok(Ok(CommandResult::PersonalAgent {
                    agent: agent(store, &person)?,
                }))
            })
            .await
        }
        CommandBody::SetPersonalAgentName { name } => {
            let name = name.as_deref().map(agent_name).transpose()?;
            run(store, move |store| {
                store.set_agent_name(&person, name.as_deref())?;
                Ok(Ok(CommandResult::PersonalAgent {
                    agent: agent(store, &person)?,
                }))
            })
            .await
        }
        CommandBody::SetPersonalAgentDefaults {
            default_name,
            prompt,
        } => {
            let default_name = agent_name(&default_name)?;
            if prompt.len() > MAX_AGENT_PROMPT_BYTES {
                return Err(bad_request(format!(
                    "the agent prompt is {MAX_AGENT_PROMPT_BYTES} bytes at most; this one is {}",
                    prompt.len()
                )));
            }
            run(store, move |store| {
                store.set_agent_defaults(&default_name, prompt.trim())?;
                Ok(Ok(CommandResult::PersonalAgent {
                    agent: agent(store, &person)?,
                }))
            })
            .await
        }
        CommandBody::SetPersonalAgentEnabled { enabled } => {
            run(store, move |store| {
                store.set_personal_agent_enabled(enabled)?;
                Ok(Ok(CommandResult::PersonalAgent {
                    agent: agent(store, &person)?,
                }))
            })
            .await
        }
        CommandBody::ListLedger => {
            run(store, move |store| {
                Ok(Ok(CommandResult::Ledger {
                    entries: store.ledger(&person)?,
                }))
            })
            .await
        }
        CommandBody::PutLedgerEntry { entry_id, entry } => {
            let spec = ledger_spec(entry)?;
            run(store, move |store| {
                put_entry(store, &person, entry_id, spec, now)
            })
            .await
        }
        CommandBody::DeleteLedgerEntry { entry_id } => {
            run(store, move |store| {
                Ok(if store.delete_ledger_entry(&person, &entry_id)? {
                    Ok(CommandResult::Applied)
                } else {
                    Err(no_entry(&entry_id))
                })
            })
            .await
        }
        CommandBody::GetPersonalMemory => {
            run(store, move |store| {
                Ok(Ok(CommandResult::PersonalMemory {
                    facts: store.personal_facts(&person)?,
                }))
            })
            .await
        }
        CommandBody::SetPersonalFact { fact_id, text } => {
            let text = fact_text(&text)?;
            run(store, move |store| {
                put_fact(store, &person, fact_id, text, now)
            })
            .await
        }
        CommandBody::DeletePersonalFact { fact_id } => {
            run(store, move |store| {
                if !store.delete_personal_fact(&person, &fact_id)? {
                    return Ok(Err(no_fact(&fact_id)));
                }
                Ok(Ok(CommandResult::PersonalMemory {
                    facts: store.personal_facts(&person)?,
                }))
            })
            .await
        }
        _ => Err(ErrorInfo {
            code: ErrorCode::Internal,
            message: "not a personal agent command".into(),
        }),
    }
}

/// Runs `call` on the store; its own refusal, or the store failing as `internal`.
async fn run(
    store: &Arc<Mutex<HubStore>>,
    call: impl FnOnce(&mut HubStore) -> Result<std::result::Result<CommandResult, ErrorInfo>>
    + Send
    + 'static,
) -> std::result::Result<CommandResult, ErrorInfo> {
    blocking(store, call).await.unwrap_or_else(|err| {
        warn!("a personal agent command failed: {err:#}");
        Err(ErrorInfo {
            code: ErrorCode::Internal,
            message: format!("{err:#}"),
        })
    })
}

/// `person`'s agent as it stands.
fn agent(store: &HubStore, person: &UserId) -> Result<PersonalAgent> {
    let (default_name, prompt) = store.agent_defaults()?;
    let name = store.agent_name(person)?;
    Ok(PersonalAgent {
        enabled: store.personal_agent_enabled()?,
        named: name.is_some(),
        name: name.unwrap_or_else(|| default_name.clone()),
        default_name,
        prompt,
        session: None,
        waiting: None,
    })
}

fn put_entry(
    store: &mut HubStore,
    person: &UserId,
    entry_id: Option<LedgerEntryId>,
    spec: LedgerEntrySpec,
    now: Timestamp,
) -> Result<std::result::Result<CommandResult, ErrorInfo>> {
    let entry = match entry_id {
        Some(entry_id) => {
            let Some(old) = store.ledger_entry(person, &entry_id)? else {
                return Ok(Err(no_entry(&entry_id)));
            };
            LedgerEntry {
                spec,
                updated_at: now,
                ..old
            }
        }
        None => {
            if store.ledger_len(person)? >= MAX_LEDGER_ENTRIES {
                return Ok(Err(bad_request(format!(
                    "the ledger is full: it holds {MAX_LEDGER_ENTRIES} entries at most. Delete \
                     finished or dropped ones first"
                ))));
            }
            LedgerEntry {
                entry_id: LedgerEntryId::new(ulid::Ulid::generate().to_string()),
                spec,
                created_at: now,
                updated_at: now,
            }
        }
    };
    if !store.put_ledger_entry(person, &entry)? {
        return Ok(Err(no_entry(&entry.entry_id)));
    }
    Ok(Ok(CommandResult::LedgerEntry { entry }))
}

fn put_fact(
    store: &mut HubStore,
    person: &UserId,
    fact_id: Option<FactId>,
    text: String,
    now: Timestamp,
) -> Result<std::result::Result<CommandResult, ErrorInfo>> {
    let facts = store.personal_facts(person)?;
    let id = match fact_id {
        Some(id) if facts.iter().any(|fact| fact.id == id) => id,
        Some(id) => return Ok(Err(no_fact(&id))),
        None if facts.len() >= MAX_PERSONAL_FACTS => {
            return Ok(Err(bad_request(format!(
                "the memory is full: it holds {MAX_PERSONAL_FACTS} facts at most. Merge this \
                 into a fact it has (`fact_id`), or forget the least useful one first"
            ))));
        }
        None => FactId::new(ulid::Ulid::generate().to_string()),
    };
    let fact = PersonalFact {
        id,
        text,
        learned_at: now,
    };
    if !store.put_personal_fact(person, &fact)? {
        return Ok(Err(no_fact(&fact.id)));
    }
    Ok(Ok(CommandResult::PersonalMemory {
        facts: store.personal_facts(person)?,
    }))
}

/// `text` on one line, without the whitespace around it.
pub(crate) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `name` as an agent's name: one line of at most [`MAX_AGENT_NAME_CHARS`].
fn agent_name(name: &str) -> std::result::Result<String, ErrorInfo> {
    let name = one_line(name);
    if name.is_empty() {
        return Err(bad_request("an agent's name cannot be empty".into()));
    }
    let chars = name.chars().count();
    if chars > MAX_AGENT_NAME_CHARS {
        return Err(bad_request(format!(
            "an agent's name is {MAX_AGENT_NAME_CHARS} characters at most; this one has {chars}"
        )));
    }
    Ok(name)
}

/// `text` as a fact: one line of at most [`MAX_PERSONAL_FACT_CHARS`], and no secret.
fn fact_text(text: &str) -> std::result::Result<String, ErrorInfo> {
    let text = one_line(text);
    if text.is_empty() {
        return Err(bad_request("a fact cannot be empty".into()));
    }
    let chars = text.chars().count();
    if chars > MAX_PERSONAL_FACT_CHARS {
        return Err(bad_request(format!(
            "a fact is one short line of {MAX_PERSONAL_FACT_CHARS} characters at most; this one \
             has {chars}. Keep only what a future conversation needs"
        )));
    }
    if looks_secret(&text) {
        return Err(bad_request(
            "this looks like it holds a secret, such as a token, key or password; secrets are \
             never kept in memory: keep them in the hub's secrets"
                .into(),
        ));
    }
    Ok(text)
}

/// `spec` with its goal on one line, within [`MAX_LEDGER_ENTRY_BYTES`].
fn ledger_spec(mut spec: LedgerEntrySpec) -> std::result::Result<LedgerEntrySpec, ErrorInfo> {
    spec.goal = one_line(&spec.goal);
    if spec.goal.is_empty() {
        return Err(bad_request("a ledger entry's goal cannot be empty".into()));
    }
    let bytes = spec.goal.len()
        + [&spec.decisions, &spec.prs, &spec.open_questions]
            .into_iter()
            .flatten()
            .map(String::len)
            .sum::<usize>();
    if bytes > MAX_LEDGER_ENTRY_BYTES {
        return Err(bad_request(format!(
            "a ledger entry holds {MAX_LEDGER_ENTRY_BYTES} bytes of text at most; this one has \
             {bytes}. Keep pointers and summaries: the work's details belong in its session and \
             the repo"
        )));
    }
    Ok(spec)
}

fn bad_request(message: String) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::BadRequest,
        message,
    }
}

fn no_entry(id: &LedgerEntryId) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::NotFound,
        message: format!("your ledger has no entry {id}"),
    }
}

fn no_fact(id: &FactId) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::NotFound,
        message: format!("your memory has no fact {id}"),
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{DEFAULT_AGENT_NAME, LedgerStatus};

    use super::*;

    fn ada() -> UserId {
        UserId::new("4f1c2b0e-0000-4000-8000-00000000000a")
    }

    fn bob() -> UserId {
        UserId::new("4f1c2b0e-0000-4000-8000-00000000000b")
    }

    fn spec(goal: &str) -> LedgerEntrySpec {
        LedgerEntrySpec {
            goal: goal.into(),
            session: None,
            status: LedgerStatus::Active,
            decisions: Vec::new(),
            prs: Vec::new(),
            open_questions: Vec::new(),
        }
    }

    fn code(result: std::result::Result<CommandResult, ErrorInfo>) -> ErrorCode {
        result.unwrap_err().code
    }

    #[tokio::test]
    async fn each_person_has_their_own_agent_ledger_and_memory() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            HubStore::open(dir.path().join("hub.db")).unwrap(),
        ));

        let CommandResult::PersonalAgent { agent: fresh } =
            command(&store, &ada(), CommandBody::GetPersonalAgent)
                .await
                .unwrap()
        else {
            panic!("not an agent");
        };
        assert_eq!(fresh.name, DEFAULT_AGENT_NAME);
        assert!(!fresh.named);

        let defaults = CommandBody::SetPersonalAgentDefaults {
            default_name: " Rex ".into(),
            prompt: "Answer briefly.\n".into(),
        };
        command(&store, &ada(), defaults).await.unwrap();
        let name = CommandBody::SetPersonalAgentName {
            name: Some("Pip\nthe agent".into()),
        };
        let CommandResult::PersonalAgent { agent } = command(&store, &ada(), name).await.unwrap()
        else {
            panic!("not an agent");
        };
        assert_eq!(
            agent,
            PersonalAgent {
                enabled: false,
                name: "Pip the agent".into(),
                named: true,
                default_name: "Rex".into(),
                prompt: "Answer briefly.".into(),
                session: None,
                waiting: None,
            }
        );
        let CommandResult::PersonalAgent { agent } =
            command(&store, &bob(), CommandBody::GetPersonalAgent)
                .await
                .unwrap()
        else {
            panic!("not an agent");
        };
        assert_eq!((agent.name.as_str(), agent.named), ("Rex", false));

        let put = CommandBody::PutLedgerEntry {
            entry_id: None,
            entry: spec("Fix the\npadding"),
        };
        let CommandResult::LedgerEntry { entry } = command(&store, &ada(), put).await.unwrap()
        else {
            panic!("not an entry");
        };
        assert_eq!(entry.spec.goal, "Fix the padding");
        let mut done = spec("Fix the padding");
        done.status = LedgerStatus::Done;
        let replace = |entry_id: &LedgerEntryId| CommandBody::PutLedgerEntry {
            entry_id: Some(entry_id.clone()),
            entry: done.clone(),
        };
        assert_eq!(
            code(command(&store, &bob(), replace(&entry.entry_id)).await),
            ErrorCode::NotFound
        );
        let CommandResult::LedgerEntry { entry: kept } =
            command(&store, &ada(), replace(&entry.entry_id))
                .await
                .unwrap()
        else {
            panic!("not an entry");
        };
        assert_eq!(kept.created_at, entry.created_at);
        assert_eq!(kept.spec.status, LedgerStatus::Done);
        let CommandResult::Ledger { entries } = command(&store, &bob(), CommandBody::ListLedger)
            .await
            .unwrap()
        else {
            panic!("not a ledger");
        };
        assert!(entries.is_empty(), "another person's ledger is not read");
        let delete = || CommandBody::DeleteLedgerEntry {
            entry_id: entry.entry_id.clone(),
        };
        assert_eq!(
            code(command(&store, &bob(), delete()).await),
            ErrorCode::NotFound
        );
        command(&store, &ada(), delete()).await.unwrap();

        let remember = CommandBody::SetPersonalFact {
            fact_id: None,
            text: "Prefers squash merges".into(),
        };
        let CommandResult::PersonalMemory { facts } =
            command(&store, &ada(), remember).await.unwrap()
        else {
            panic!("not a memory");
        };
        let fact_id = facts[0].id.clone();
        let CommandResult::PersonalMemory { facts } =
            command(&store, &bob(), CommandBody::GetPersonalMemory)
                .await
                .unwrap()
        else {
            panic!("not a memory");
        };
        assert!(facts.is_empty(), "another person's memory is not read");
        let forget = || CommandBody::DeletePersonalFact {
            fact_id: fact_id.clone(),
        };
        assert_eq!(
            code(command(&store, &bob(), forget()).await),
            ErrorCode::NotFound
        );
        let edit = CommandBody::SetPersonalFact {
            fact_id: Some(fact_id.clone()),
            text: "Prefers rebase merges".into(),
        };
        assert_eq!(
            code(command(&store, &bob(), edit).await),
            ErrorCode::NotFound
        );
        let CommandResult::PersonalMemory { facts } =
            command(&store, &ada(), forget()).await.unwrap()
        else {
            panic!("not a memory");
        };
        assert!(facts.is_empty());
    }

    #[tokio::test]
    async fn bad_names_facts_and_entries_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(
            HubStore::open(dir.path().join("hub.db")).unwrap(),
        ));
        let refused = [
            CommandBody::SetPersonalAgentName {
                name: Some("  ".into()),
            },
            CommandBody::SetPersonalAgentName {
                name: Some("x".repeat(MAX_AGENT_NAME_CHARS + 1)),
            },
            CommandBody::SetPersonalAgentDefaults {
                default_name: "Rex".into(),
                prompt: "x".repeat(MAX_AGENT_PROMPT_BYTES + 1),
            },
            CommandBody::SetPersonalFact {
                fact_id: None,
                text: "the deploy token: ghp_abcdefghijklmnopqrstuvwxyz0123".into(),
            },
            CommandBody::SetPersonalFact {
                fact_id: None,
                text: "x".repeat(MAX_PERSONAL_FACT_CHARS + 1),
            },
            CommandBody::PutLedgerEntry {
                entry_id: None,
                entry: spec(" "),
            },
            CommandBody::PutLedgerEntry {
                entry_id: None,
                entry: LedgerEntrySpec {
                    decisions: vec!["x".repeat(MAX_LEDGER_ENTRY_BYTES)],
                    ..spec("Fix the padding")
                },
            },
        ];
        for body in refused {
            assert_eq!(
                code(command(&store, &ada(), body.clone()).await),
                ErrorCode::BadRequest,
                "{body:?}"
            );
        }
        let store = store.lock().unwrap();
        assert_eq!(store.agent_name(&ada()).unwrap(), None);
        assert_eq!(store.agent_defaults().unwrap().0, DEFAULT_AGENT_NAME);
        assert!(store.personal_facts(&ada()).unwrap().is_empty());
        assert!(store.ledger(&ada()).unwrap().is_empty());
    }
}
