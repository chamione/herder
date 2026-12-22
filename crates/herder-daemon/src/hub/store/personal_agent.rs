//! The personal agents' state in the hub's database (`docs/specs/personal-agent.md`): the
//! hub's default name and agent prompt, and per person their agent's name, ledger and memory.
//!
//! Every per-person read and write takes the person and touches only their rows: an entry or
//! fact id of another person's is as unknown as one that never existed. What a change may
//! hold is checked before it gets here ([`crate::hub::personal_agent`]).

use herder_protocol::{
    DEFAULT_AGENT_NAME, FactId, HostId, LedgerEntry, LedgerEntryId, LedgerEntrySpec, LedgerSession,
    LedgerStatus, PersonalFact, SessionId, UserId,
};
use herder_store::SqlTime;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, params};

use super::{HubStore, Result};

/// An entry's columns, in the order [`entry_from_row`] reads them.
const ENTRY: &str = "SELECT entry_id, goal, session_id, host_id, status, decisions, prs,
       open_questions, created_at, updated_at
     FROM ledger_entries";

impl HubStore {
    /// The hub's default agent name and agent prompt: [`DEFAULT_AGENT_NAME`] and none until
    /// an owner sets them.
    pub fn agent_defaults(&self) -> Result<(String, String)> {
        Ok(self
            .conn
            .prepare_cached("SELECT default_name, prompt FROM personal_agent_defaults")?
            .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
            .unwrap_or_else(|| (DEFAULT_AGENT_NAME.to_owned(), String::new())))
    }

    /// Replaces the hub's default agent name and agent prompt.
    pub fn set_agent_defaults(&mut self, default_name: &str, prompt: &str) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO personal_agent_defaults (id, default_name, prompt) VALUES (1, ?1, ?2)
                 ON CONFLICT (id) DO UPDATE SET default_name = excluded.default_name,
                     prompt = excluded.prompt",
            )?
            .execute([default_name, prompt])?;
        Ok(())
    }

    /// Whether the hub's Personal agent integration is on; off until an owner turns it on.
    pub fn personal_agent_enabled(&self) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM personal_agent_integration")?
            .exists([])?)
    }

    /// Turns the hub's Personal agent integration on or off.
    pub fn set_personal_agent_enabled(&mut self, enabled: bool) -> Result<()> {
        let sql = if enabled {
            "INSERT OR IGNORE INTO personal_agent_integration (id) VALUES (1)"
        } else {
            "DELETE FROM personal_agent_integration"
        };
        self.conn.prepare_cached(sql)?.execute([])?;
        Ok(())
    }

    /// The name `person` gave their agent; `None` while it has the hub's default.
    pub fn agent_name(&self, person: &UserId) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT name FROM personal_agent_names WHERE person_id = ?1")?
            .query_row([person.as_str()], |row| row.get(0))
            .optional()?)
    }

    /// Names `person`'s agent, or with `None` gives it the hub's default again.
    pub fn set_agent_name(&mut self, person: &UserId, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) => self
                .conn
                .prepare_cached(
                    "INSERT INTO personal_agent_names (person_id, name) VALUES (?1, ?2)
                     ON CONFLICT (person_id) DO UPDATE SET name = excluded.name",
                )?
                .execute([person.as_str(), name])?,
            None => self
                .conn
                .prepare_cached("DELETE FROM personal_agent_names WHERE person_id = ?1")?
                .execute([person.as_str()])?,
        };
        Ok(())
    }

    /// `person`'s ledger, most recently changed first.
    pub fn ledger(&self, person: &UserId) -> Result<Vec<LedgerEntry>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{ENTRY} WHERE person_id = ?1
                 ORDER BY unixepoch(updated_at, 'subsec') DESC, rowid DESC"
            ))?
            .query_map([person.as_str()], entry_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// An entry of `person`'s ledger; `None` for one not theirs.
    pub fn ledger_entry(&self, person: &UserId, id: &LedgerEntryId) -> Result<Option<LedgerEntry>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{ENTRY} WHERE entry_id = ?1 AND person_id = ?2"))?
            .query_row([id.as_str(), person.as_str()], entry_from_row)
            .optional()?)
    }

    /// How many entries `person`'s ledger holds.
    pub fn ledger_len(&self, person: &UserId) -> Result<usize> {
        Ok(self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM ledger_entries WHERE person_id = ?1")?
            .query_row([person.as_str()], |row| row.get(0))?)
    }

    /// Keeps `entry` in `person`'s ledger, replacing theirs of its id; false, keeping nothing,
    /// when its id is another person's entry.
    pub fn put_ledger_entry(&mut self, person: &UserId, entry: &LedgerEntry) -> Result<bool> {
        let spec = &entry.spec;
        let session = spec.session.as_ref();
        let kept = self
            .conn
            .prepare_cached(
                "INSERT INTO ledger_entries (entry_id, person_id, goal, session_id, host_id,
                    status, decisions, prs, open_questions, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (entry_id) DO UPDATE SET goal = excluded.goal,
                     session_id = excluded.session_id, host_id = excluded.host_id,
                     status = excluded.status, decisions = excluded.decisions,
                     prs = excluded.prs, open_questions = excluded.open_questions,
                     created_at = excluded.created_at, updated_at = excluded.updated_at
                 WHERE person_id = excluded.person_id",
            )?
            .execute(params![
                entry.entry_id.as_str(),
                person.as_str(),
                spec.goal,
                session.map(|s| s.session_id.as_str()),
                session.map(|s| s.host_id.as_str()),
                status_name(spec.status),
                serde_json::to_string(&spec.decisions)?,
                serde_json::to_string(&spec.prs)?,
                serde_json::to_string(&spec.open_questions)?,
                SqlTime(entry.created_at),
                SqlTime(entry.updated_at),
            ])?;
        Ok(kept == 1)
    }

    /// The people whose ledger has `session` in an active or blocked entry: whose agents
    /// watch it.
    pub fn ledger_watchers(&self, session: &SessionId) -> Result<Vec<UserId>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT DISTINCT person_id FROM ledger_entries
                 WHERE session_id = ?1 AND status IN ('active', 'blocked') ORDER BY person_id",
            )?
            .query_map([session.as_str()], |row| {
                Ok(UserId::new(row.get::<_, String>(0)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Drops an entry of `person`'s ledger; false for one not theirs.
    pub fn delete_ledger_entry(&mut self, person: &UserId, id: &LedgerEntryId) -> Result<bool> {
        let deleted = self
            .conn
            .prepare_cached("DELETE FROM ledger_entries WHERE entry_id = ?1 AND person_id = ?2")?
            .execute([id.as_str(), person.as_str()])?;
        Ok(deleted == 1)
    }

    /// What `person`'s agent remembers about them, oldest first; an edited fact keeps its
    /// place.
    pub fn personal_facts(&self, person: &UserId) -> Result<Vec<PersonalFact>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT fact_id, text, learned_at FROM personal_facts WHERE person_id = ?1
                 ORDER BY rowid",
            )?
            .query_map([person.as_str()], |row| {
                Ok(PersonalFact {
                    id: FactId::new(row.get::<_, String>(0)?),
                    text: row.get(1)?,
                    learned_at: row.get::<_, SqlTime>(2)?.0,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Keeps `fact` in `person`'s memory, replacing theirs of its id in its place; false,
    /// keeping nothing, when its id is another person's fact.
    pub fn put_personal_fact(&mut self, person: &UserId, fact: &PersonalFact) -> Result<bool> {
        let kept = self
            .conn
            .prepare_cached(
                "INSERT INTO personal_facts (fact_id, person_id, text, learned_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (fact_id) DO UPDATE SET text = excluded.text,
                     learned_at = excluded.learned_at
                 WHERE person_id = excluded.person_id",
            )?
            .execute(params![
                fact.id.as_str(),
                person.as_str(),
                fact.text,
                SqlTime(fact.learned_at),
            ])?;
        Ok(kept == 1)
    }

    /// Drops a fact from `person`'s memory; false for one not theirs.
    pub fn delete_personal_fact(&mut self, person: &UserId, id: &FactId) -> Result<bool> {
        let deleted = self
            .conn
            .prepare_cached("DELETE FROM personal_facts WHERE fact_id = ?1 AND person_id = ?2")?
            .execute([id.as_str(), person.as_str()])?;
        Ok(deleted == 1)
    }
}

fn status_name(status: LedgerStatus) -> &'static str {
    match status {
        LedgerStatus::Active => "active",
        LedgerStatus::Blocked => "blocked",
        LedgerStatus::Done => "done",
        LedgerStatus::Dropped => "dropped",
    }
}

fn status_from_name(name: &str) -> Option<LedgerStatus> {
    Some(match name {
        "active" => LedgerStatus::Active,
        "blocked" => LedgerStatus::Blocked,
        "done" => LedgerStatus::Done,
        "dropped" => LedgerStatus::Dropped,
        _ => return None,
    })
}

/// A JSON list of strings in column `index`.
fn texts(row: &Row<'_>, index: usize) -> rusqlite::Result<Vec<String>> {
    let text: String = row.get(index)?;
    serde_json::from_str(&text)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e)))
}

fn entry_from_row(row: &Row<'_>) -> rusqlite::Result<LedgerEntry> {
    let session_id: Option<String> = row.get(2)?;
    let host_id: Option<String> = row.get(3)?;
    // The table's check keeps both or neither.
    let session = session_id
        .zip(host_id)
        .map(|(session_id, host_id)| LedgerSession {
            session_id: SessionId::new(session_id),
            host_id: HostId::new(host_id),
        });
    let status: String = row.get(4)?;
    // The table's check keeps the status one of these.
    let status = status_from_name(&status)
        .ok_or_else(|| rusqlite::Error::InvalidColumnType(4, "status".into(), Type::Text))?;
    Ok(LedgerEntry {
        entry_id: LedgerEntryId::new(row.get::<_, String>(0)?),
        spec: LedgerEntrySpec {
            goal: row.get(1)?,
            session,
            status,
            decisions: texts(row, 5)?,
            prs: texts(row, 6)?,
            open_questions: texts(row, 7)?,
        },
        created_at: row.get::<_, SqlTime>(8)?.0,
        updated_at: row.get::<_, SqlTime>(9)?.0,
    })
}

#[cfg(test)]
mod tests {
    use herder_protocol::Timestamp;
    use rusqlite::Connection;

    use super::*;
    use crate::hub::store::MIGRATIONS;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn ada() -> UserId {
        UserId::new("4f1c2b0e-0000-4000-8000-00000000000a")
    }

    fn bob() -> UserId {
        UserId::new("4f1c2b0e-0000-4000-8000-00000000000b")
    }

    fn entry(id: &str, updated_at: &str) -> LedgerEntry {
        LedgerEntry {
            entry_id: LedgerEntryId::new(id),
            spec: LedgerEntrySpec {
                goal: "Fix the padding on the session list".into(),
                session: Some(LedgerSession {
                    session_id: SessionId::new("01J9SESSION"),
                    host_id: HostId::new("01J9MAC"),
                }),
                status: LedgerStatus::Blocked,
                decisions: vec!["Use the system inset".into()],
                prs: vec!["https://github.com/herder-sh/herder/pull/1300".into()],
                open_questions: vec!["Should the iPad match?".into()],
            },
            created_at: at("2027-01-15T08:00:00Z"),
            updated_at: at(updated_at),
        }
    }

    fn fact(id: &str, text: &str) -> PersonalFact {
        PersonalFact {
            id: FactId::new(id),
            text: text.into(),
            learned_at: at("2027-01-15T08:00:00Z"),
        }
    }

    #[test]
    fn the_state_survives_a_reopen_and_defaults_until_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(
            store.agent_defaults().unwrap(),
            (DEFAULT_AGENT_NAME.to_owned(), String::new())
        );
        assert_eq!(store.agent_name(&ada()).unwrap(), None);
        assert!(!store.personal_agent_enabled().unwrap());

        store
            .set_agent_defaults("Rex", "Answer in British English.")
            .unwrap();
        store.set_personal_agent_enabled(true).unwrap();
        store.set_personal_agent_enabled(true).unwrap();
        store.set_agent_name(&ada(), Some("Pip")).unwrap();
        let mut bare = entry("01J9BARE", "2027-01-15T10:00:00.5Z");
        bare.spec.session = None;
        bare.spec.status = LedgerStatus::Active;
        bare.spec.decisions.clear();
        bare.spec.prs.clear();
        bare.spec.open_questions.clear();
        assert!(store.put_ledger_entry(&ada(), &bare).unwrap());
        let padding = entry("01J9PADDING", "2027-01-15T09:00:00Z");
        assert!(store.put_ledger_entry(&ada(), &padding).unwrap());
        assert!(
            store
                .put_personal_fact(&ada(), &fact("01J9F1", "Squash merges"))
                .unwrap()
        );
        assert!(
            store
                .put_personal_fact(&ada(), &fact("01J9F2", "Vilnius"))
                .unwrap()
        );
        drop(store);

        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(
            store.agent_defaults().unwrap(),
            ("Rex".to_owned(), "Answer in British English.".to_owned())
        );
        assert_eq!(store.agent_name(&ada()).unwrap().as_deref(), Some("Pip"));
        assert!(store.personal_agent_enabled().unwrap());
        store.set_personal_agent_enabled(false).unwrap();
        assert!(!store.personal_agent_enabled().unwrap());
        assert_eq!(
            store.ledger(&ada()).unwrap(),
            vec![bare.clone(), padding.clone()],
            "most recently changed first"
        );
        assert_eq!(store.ledger_len(&ada()).unwrap(), 2);

        let mut done = padding.clone();
        done.spec.status = LedgerStatus::Done;
        done.updated_at = at("2027-01-15T11:00:00Z");
        assert!(store.put_ledger_entry(&ada(), &done).unwrap());
        assert_eq!(store.ledger(&ada()).unwrap(), vec![done.clone(), bare]);

        let edited = fact("01J9F1", "Squash merges, one PR per issue");
        assert!(store.put_personal_fact(&ada(), &edited).unwrap());
        assert_eq!(
            store.personal_facts(&ada()).unwrap(),
            vec![edited, fact("01J9F2", "Vilnius")],
            "an edited fact keeps its place"
        );

        store.set_agent_name(&ada(), None).unwrap();
        assert_eq!(store.agent_name(&ada()).unwrap(), None);
        assert!(store.delete_ledger_entry(&ada(), &done.entry_id).unwrap());
        assert!(
            store
                .delete_personal_fact(&ada(), &FactId::new("01J9F2"))
                .unwrap()
        );
        assert_eq!(store.ledger_len(&ada()).unwrap(), 1);
        assert_eq!(store.personal_facts(&ada()).unwrap().len(), 1);
    }

    #[test]
    fn one_person_never_reads_or_changes_anothers_ledger_or_memory() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let theirs = entry("01J9ADA", "2027-01-15T09:00:00Z");
        assert!(store.put_ledger_entry(&ada(), &theirs).unwrap());
        assert!(
            store
                .put_personal_fact(&ada(), &fact("01J9FADA", "Squash merges"))
                .unwrap()
        );
        store.set_agent_name(&ada(), Some("Pip")).unwrap();

        assert!(store.ledger(&bob()).unwrap().is_empty());
        assert_eq!(store.ledger_len(&bob()).unwrap(), 0);
        assert_eq!(store.ledger_entry(&bob(), &theirs.entry_id).unwrap(), None);
        assert!(store.personal_facts(&bob()).unwrap().is_empty());
        assert_eq!(store.agent_name(&bob()).unwrap(), None);

        let mut taken = theirs.clone();
        taken.spec.goal = "Taken over".into();
        assert!(
            !store.put_ledger_entry(&bob(), &taken).unwrap(),
            "an entry id of another person's is not replaced"
        );
        assert!(!store.delete_ledger_entry(&bob(), &theirs.entry_id).unwrap());
        assert!(
            !store
                .put_personal_fact(&bob(), &fact("01J9FADA", "Rebase merges"))
                .unwrap()
        );
        assert!(
            !store
                .delete_personal_fact(&bob(), &FactId::new("01J9FADA"))
                .unwrap()
        );
        store.set_agent_name(&bob(), None).unwrap();

        assert_eq!(store.ledger(&ada()).unwrap(), vec![theirs.clone()]);
        assert_eq!(
            store.ledger_entry(&ada(), &theirs.entry_id).unwrap(),
            Some(theirs)
        );
        assert_eq!(
            store.personal_facts(&ada()).unwrap(),
            vec![fact("01J9FADA", "Squash merges")]
        );
        assert_eq!(store.agent_name(&ada()).unwrap().as_deref(), Some("Pip"));
    }

    #[test]
    fn a_hub_from_before_personal_agents_migrates_with_its_jobs_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let conn = Connection::open(&path).unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|sql| sql.contains("CREATE TABLE personal_agent_defaults"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as u32)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO scheduled_jobs (id, enabled_at) VALUES (1, '2027-01-15T08:00:00Z');",
        )
        .unwrap();
        drop(conn);

        let mut store = HubStore::open(&path).unwrap();
        assert!(store.scheduled_jobs().unwrap().is_some());
        assert!(!store.personal_agent_enabled().unwrap());
        assert_eq!(store.agent_defaults().unwrap().0, DEFAULT_AGENT_NAME);
        assert!(store.ledger(&ada()).unwrap().is_empty());
        assert!(
            store
                .put_ledger_entry(&ada(), &entry("01J9ADA", "2027-01-15T09:00:00Z"))
                .unwrap()
        );
    }
}
