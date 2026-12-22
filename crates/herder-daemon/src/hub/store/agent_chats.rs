//! What the hub keeps for each person's agent across its own restarts
//! (`docs/specs/personal-agent.md`, Decided in P39.10): notes it has not delivered to the agent
//! yet, the chat thread each piece of work was started from, and the thread the person wrote in
//! last.
//!
//! Every read and write of one person's rows takes the person. A note is kept once per
//! message id, and a person keeps [`MAX_AGENT_NOTES`] at most: the oldest make room.

use herder_protocol::{AgentMessage, HostId, PersonId, SessionId, ThreadLink};
use rusqlite::types::Type;
use rusqlite::{Row, params};

use super::{HubStore, Result};

/// Notes kept for one person's agent at most.
pub const MAX_AGENT_NOTES: usize = 200;

/// A note for a person's agent, kept until its machine takes it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentNote {
    /// What it says.
    pub text: String,
    /// Who it is from and its key, which keys it here too.
    pub message: AgentMessage,
}

/// Every person's agent's chat threads, as the hub reads them back when it starts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentThreads {
    /// The thread each piece of work was started from: its person, its session, and the bot's
    /// machine and thread.
    pub work: Vec<(PersonId, SessionId, HostId, ThreadLink)>,
    /// The thread each person wrote in last.
    pub last: Vec<(PersonId, HostId, ThreadLink)>,
}

impl HubStore {
    /// Keeps `note` for `person`'s agent, once per message id; their oldest go past
    /// [`MAX_AGENT_NOTES`].
    pub fn put_agent_note(&mut self, person: &PersonId, note: &AgentNote) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.prepare_cached(
            "INSERT INTO agent_notes (person_id, message_id, text, message) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (person_id, message_id) DO NOTHING",
        )?
        .execute(params![
            person.as_str(),
            note.message.message_id,
            note.text,
            serde_json::to_string(&note.message)?,
        ])?;
        tx.prepare_cached(
            "DELETE FROM agent_notes WHERE person_id = ?1 AND rowid NOT IN
                 (SELECT rowid FROM agent_notes WHERE person_id = ?1 ORDER BY rowid DESC LIMIT ?2)",
        )?
        .execute(params![person.as_str(), MAX_AGENT_NOTES])?;
        tx.commit()?;
        Ok(())
    }

    /// The notes kept for `person`'s agent, oldest first.
    pub fn agent_notes(&self, person: &PersonId) -> Result<Vec<AgentNote>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT text, message FROM agent_notes WHERE person_id = ?1 ORDER BY rowid",
            )?
            .query_map([person.as_str()], |row| {
                Ok(AgentNote {
                    text: row.get(0)?,
                    message: json(row, 1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Drops the note `message_id` of `person`'s agent; false when none was kept.
    pub fn delete_agent_note(&mut self, person: &PersonId, message_id: &str) -> Result<bool> {
        let deleted = self
            .conn
            .prepare_cached("DELETE FROM agent_notes WHERE person_id = ?1 AND message_id = ?2")?
            .execute([person.as_str(), message_id])?;
        Ok(deleted == 1)
    }

    /// Keeps `link`, of `host`'s bot, as the thread `person`'s work `session` was started from;
    /// false, keeping nothing, when the work already has one.
    pub fn put_work_thread(
        &mut self,
        person: &PersonId,
        session: &SessionId,
        host: &HostId,
        link: &ThreadLink,
    ) -> Result<bool> {
        let kept = self
            .conn
            .prepare_cached(
                "INSERT INTO agent_work_threads (person_id, session_id, host_id, link)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT (person_id, session_id) DO NOTHING",
            )?
            .execute(params![
                person.as_str(),
                session.as_str(),
                host.as_str(),
                serde_json::to_string(link)?,
            ])?;
        Ok(kept == 1)
    }

    /// Keeps `link`, of `host`'s bot, as the thread `person` wrote in last.
    pub fn set_last_thread(
        &mut self,
        person: &PersonId,
        host: &HostId,
        link: &ThreadLink,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO agent_last_threads (person_id, host_id, link) VALUES (?1, ?2, ?3)
                 ON CONFLICT (person_id) DO UPDATE SET host_id = excluded.host_id,
                     link = excluded.link",
            )?
            .execute(params![
                person.as_str(),
                host.as_str(),
                serde_json::to_string(link)?,
            ])?;
        Ok(())
    }

    /// Every person's agent's chat threads.
    pub fn agent_threads(&self) -> Result<AgentThreads> {
        let work = self
            .conn
            .prepare_cached(
                "SELECT person_id, session_id, host_id, link FROM agent_work_threads
                 ORDER BY rowid",
            )?
            .query_map([], |row| {
                Ok((
                    PersonId::new(row.get::<_, String>(0)?),
                    SessionId::new(row.get::<_, String>(1)?),
                    HostId::new(row.get::<_, String>(2)?),
                    json(row, 3)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let last = self
            .conn
            .prepare_cached("SELECT person_id, host_id, link FROM agent_last_threads")?
            .query_map([], |row| {
                Ok((
                    PersonId::new(row.get::<_, String>(0)?),
                    HostId::new(row.get::<_, String>(1)?),
                    json(row, 2)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(AgentThreads { work, last })
    }
}

/// The JSON value in column `index`.
fn json<T: serde::de::DeserializeOwned>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let text: String = row.get(index)?;
    serde_json::from_str(&text)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(e)))
}

#[cfg(test)]
mod tests {
    use herder_protocol::{BotId, BotKind, PermissionMode};

    use super::*;

    fn ada() -> PersonId {
        PersonId::new("4f1c2b0e-0000-4000-8000-00000000000a")
    }

    fn bob() -> PersonId {
        PersonId::new("4f1c2b0e-0000-4000-8000-00000000000b")
    }

    fn note(key: &str) -> AgentNote {
        AgentNote {
            text: format!("[herder] note {key}"),
            message: AgentMessage {
                sender_session_id: SessionId::new("01J9WORK"),
                message_id: key.into(),
                hop_count: 1,
                permission_ceiling: PermissionMode::FullAccess,
            },
        }
    }

    fn link(thread: &str) -> ThreadLink {
        ThreadLink {
            kind: BotKind::Slack,
            bot_id: BotId::new("trash-can"),
            channel_id: "C1".into(),
            thread_id: thread.into(),
            url: None,
        }
    }

    #[test]
    fn notes_are_kept_once_per_key_per_person_until_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();
        store
            .put_agent_note(&ada(), &note("herder-note:a:1"))
            .unwrap();
        store
            .put_agent_note(&ada(), &note("herder-note:a:2"))
            .unwrap();
        store
            .put_agent_note(&ada(), &note("herder-note:a:1"))
            .unwrap();
        drop(store);

        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(
            store.agent_notes(&ada()).unwrap(),
            vec![note("herder-note:a:1"), note("herder-note:a:2")]
        );
        assert!(store.agent_notes(&bob()).unwrap().is_empty());
        assert!(!store.delete_agent_note(&bob(), "herder-note:a:1").unwrap());
        assert!(store.delete_agent_note(&ada(), "herder-note:a:1").unwrap());
        assert_eq!(
            store.agent_notes(&ada()).unwrap(),
            vec![note("herder-note:a:2")]
        );
    }

    #[test]
    fn the_oldest_notes_make_room() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        for at in 0..=MAX_AGENT_NOTES {
            store
                .put_agent_note(&ada(), &note(&format!("k{at}")))
                .unwrap();
        }
        store.put_agent_note(&bob(), &note("k0")).unwrap();
        let kept = store.agent_notes(&ada()).unwrap();
        assert_eq!(kept.len(), MAX_AGENT_NOTES);
        assert_eq!(kept[0].message.message_id, "k1");
        assert_eq!(store.agent_notes(&bob()).unwrap().len(), 1);
    }

    #[test]
    fn threads_survive_a_reopen_and_a_works_first_thread_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let (linux, work) = (HostId::new("01J9LINUX"), SessionId::new("01J9WORK"));
        let mut store = HubStore::open(&path).unwrap();
        assert_eq!(store.agent_threads().unwrap(), AgentThreads::default());
        assert!(
            store
                .put_work_thread(&ada(), &work, &linux, &link("t1"))
                .unwrap()
        );
        assert!(
            !store
                .put_work_thread(&ada(), &work, &linux, &link("t2"))
                .unwrap()
        );
        store.set_last_thread(&ada(), &linux, &link("t1")).unwrap();
        store.set_last_thread(&ada(), &linux, &link("t2")).unwrap();
        store.set_last_thread(&bob(), &linux, &link("t3")).unwrap();
        drop(store);

        let store = HubStore::open(&path).unwrap();
        let threads = store.agent_threads().unwrap();
        assert_eq!(threads.work, vec![(ada(), work, linux.clone(), link("t1"))]);
        let mut last = threads.last;
        last.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        assert_eq!(
            last,
            vec![
                (ada(), linux.clone(), link("t2")),
                (bob(), linux, link("t3"))
            ]
        );
    }
}
