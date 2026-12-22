//! The hub's database: every host's replicated journals and fleet index, and which device
//! replicates as which host, in one SQLite file.
//!
//! Journals are kept exactly as hosts stored them ([`JournalRecord`]), so event types newer
//! than this build survive. The API is synchronous; the hub calls it from `spawn_blocking`.
//!
//! Copies are kept per host. A session another host took over keeps its id, so a second
//! host replicating a session id is that host taking the session over: the copies other hosts
//! hold are marked recovered ([`HubStore::claim`]). They stay, and keep whatever their host
//! sends when it returns, but the fleet shows only the current copy.
//!
//! Images prompts carried are kept per host the same way, beside the journals, by session and
//! attachment id ([`HubStore::put_attachment`]), up to the cap the host's hello gave: the
//! host's oldest images make room for a new one.
//!
//! Archived sessions are dropped after the hub's retention period ([`HubStore::prune`]);
//! a dropped session leaves a tombstone at the seq held, so its host, which still has it, is
//! not asked to send it again. A host and everything it replicated go only when an owner
//! forgets it ([`HubStore::forget`]).
//!
//! Secrets are kept here too, in named sets: each value encrypted under the hub's master key,
//! as ciphertext and nonce, never in plaintext. A set granted to a host lets that host fetch
//! its values, for its sessions or, by a separate grant, for its own use; every fetch is
//! recorded in the audit log, without the value.
//!
//! The skill library every linked machine has is kept here too, a row per skill with its
//! files ([`HubStore::skills`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use herder_protocol::{
    AccountId, AttachmentData, AttachmentId, Batch, Bytes, Cursor, DeviceId, EventBody,
    FILE_MEDIA_TYPE, HostId, HostReplication, HubStatus, IMAGE_MEDIA_TYPES, Image, JournalRecord,
    MAX_BATCH_EVENTS, MAX_FILE_BYTES, MAX_IMAGE_BYTES, RawEventBody, RejectReason, Seq,
    SessionHead, SessionId, SessionStatus, SessionSummary, Timestamp, UserId,
};
use herder_store::SqlTime;
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

pub(crate) mod agent_chats;
mod personal_agent;
mod schedules;
mod secrets;
mod skills;
mod trackers;
mod usage;

pub use secrets::{Grant, Sealed, SecretUse, SetDeleted};
pub use trackers::{PickedTask, TaskRunSpec, TrackerLink};

/// Migration `i` takes the schema from version `i` to `i + 1`. Append only.
const MIGRATIONS: &[&str] = &[
    "
CREATE TABLE hosts (
    device_id TEXT NOT NULL PRIMARY KEY,
    host_id   TEXT NOT NULL,
    host_name TEXT NOT NULL,
    seen_at   TEXT NOT NULL
) STRICT;
CREATE INDEX hosts_host_id ON hosts (host_id);

CREATE TABLE events (
    host_id    TEXT    NOT NULL,
    session_id TEXT    NOT NULL,
    seq        INTEGER NOT NULL,
    at         TEXT    NOT NULL,
    by         TEXT,
    event_type TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    PRIMARY KEY (host_id, session_id, seq)
) STRICT;

CREATE TABLE sessions (
    host_id    TEXT NOT NULL,
    session_id TEXT NOT NULL,
    summary    TEXT NOT NULL,
    PRIMARY KEY (host_id, session_id)
) STRICT;
",
    "
CREATE INDEX events_type ON events (host_id, session_id, event_type, seq);
",
    "
CREATE TABLE recovered (
    host_id    TEXT NOT NULL,
    session_id TEXT NOT NULL,
    to_host    TEXT NOT NULL,
    at         TEXT NOT NULL,
    PRIMARY KEY (host_id, session_id)
) STRICT;
",
    "
CREATE TABLE attachments (
    host_id       TEXT    NOT NULL,
    session_id    TEXT    NOT NULL,
    attachment_id TEXT    NOT NULL,
    media_type    TEXT    NOT NULL,
    sha256        BLOB    NOT NULL,
    data          BLOB    NOT NULL,
    PRIMARY KEY (host_id, session_id, attachment_id)
) STRICT;
",
    "
ALTER TABLE hosts ADD COLUMN attachments_cap INTEGER;
ALTER TABLE attachments ADD COLUMN size INTEGER NOT NULL DEFAULT 0;
UPDATE attachments SET size = length(data);
CREATE TABLE pruned (
    host_id    TEXT    NOT NULL,
    session_id TEXT    NOT NULL,
    seq        INTEGER NOT NULL,
    PRIMARY KEY (host_id, session_id)
) STRICT;
",
    "
CREATE TABLE secret_sets (
    name       TEXT NOT NULL PRIMARY KEY,
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE secrets (
    set_name    TEXT NOT NULL,
    name        TEXT NOT NULL,
    description TEXT NOT NULL,
    nonce       BLOB NOT NULL,
    ciphertext  BLOB NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (set_name, name)
) STRICT;

CREATE TABLE secret_grants (
    set_name TEXT NOT NULL,
    host_id  TEXT NOT NULL,
    PRIMARY KEY (set_name, host_id)
) STRICT;
CREATE INDEX secret_grants_host ON secret_grants (host_id);

CREATE TABLE secret_audit (
    id         INTEGER PRIMARY KEY,
    at         TEXT    NOT NULL,
    host_id    TEXT    NOT NULL,
    session_id TEXT    NOT NULL,
    set_name   TEXT    NOT NULL,
    name       TEXT    NOT NULL
) STRICT;
",
    // A grant is for a host's sessions, or for the host's own use; a fetch is for a session,
    // or for a purpose of the host's own.
    "
CREATE TABLE secret_grants_new (
    set_name TEXT    NOT NULL,
    host_id  TEXT    NOT NULL,
    host_use INTEGER NOT NULL,
    PRIMARY KEY (set_name, host_id, host_use)
) STRICT;
INSERT INTO secret_grants_new SELECT set_name, host_id, 0 FROM secret_grants;
DROP TABLE secret_grants;
ALTER TABLE secret_grants_new RENAME TO secret_grants;
CREATE INDEX secret_grants_host ON secret_grants (host_id);

CREATE TABLE secret_audit_new (
    id         INTEGER PRIMARY KEY,
    at         TEXT    NOT NULL,
    host_id    TEXT    NOT NULL,
    session_id TEXT,
    purpose    TEXT,
    set_name   TEXT    NOT NULL,
    name       TEXT    NOT NULL,
    CHECK ((session_id IS NULL) <> (purpose IS NULL))
) STRICT;
INSERT INTO secret_audit_new (id, at, host_id, session_id, set_name, name)
    SELECT id, at, host_id, session_id, set_name, name FROM secret_audit;
DROP TABLE secret_audit;
ALTER TABLE secret_audit_new RENAME TO secret_audit;
",
    // An image's size comes after its bytes in its row, so reading it from the table walks
    // every byte of the image; this index has it without.
    "
CREATE INDEX attachments_size ON attachments (host_id, size);
",
    // Scheduled jobs, each firing on a cron expression or once at a time, and their runs.
    "
CREATE TABLE schedules (
    schedule_id   TEXT    NOT NULL PRIMARY KEY,
    name          TEXT    NOT NULL,
    prompt        TEXT    NOT NULL,
    cron          TEXT,
    at            TEXT,
    timezone      TEXT    NOT NULL,
    project_id    TEXT    NOT NULL,
    provider      TEXT,
    model         TEXT,
    needs         TEXT    NOT NULL,
    deadline_secs INTEGER NOT NULL,
    paused        INTEGER NOT NULL,
    created_by    TEXT    NOT NULL,
    created_at    TEXT    NOT NULL,
    CHECK ((cron IS NULL) <> (at IS NULL))
) STRICT;

CREATE TABLE schedule_runs (
    run_id      TEXT NOT NULL PRIMARY KEY,
    schedule_id TEXT NOT NULL,
    fired_at    TEXT NOT NULL,
    state       TEXT NOT NULL
        CHECK (state IN ('pending', 'running', 'done', 'failed', 'skipped', 'missed')),
    host_id     TEXT,
    session_id  TEXT,
    lease_until TEXT,
    ended_at    TEXT,
    message     TEXT
) STRICT;
CREATE INDEX schedule_runs_schedule ON schedule_runs (schedule_id);
CREATE INDEX schedule_runs_active ON schedule_runs (state)
    WHERE state IN ('pending', 'running');
",
    // The Scheduled jobs integration: on since when, if it is, and the machines that ran its
    // work until P39.13. No row is off.
    "
CREATE TABLE scheduled_jobs (
    id         INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    enabled_at TEXT    NOT NULL
) STRICT;

CREATE TABLE scheduled_jobs_hosts (
    host_id TEXT NOT NULL PRIMARY KEY
) STRICT;
",
    // The personal agents' state: the hub's default name and agent prompt (no row: the
    // defaults), and per person their agent's name (no row: the hub's default), ledger and
    // memory. Every per-person row carries its person, and is only ever read by it.
    "
CREATE TABLE personal_agent_defaults (
    id           INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
    default_name TEXT    NOT NULL,
    prompt       TEXT    NOT NULL
) STRICT;

CREATE TABLE personal_agent_names (
    person_id TEXT NOT NULL PRIMARY KEY,
    name      TEXT NOT NULL
) STRICT;

CREATE TABLE ledger_entries (
    entry_id       TEXT NOT NULL PRIMARY KEY,
    person_id      TEXT NOT NULL,
    goal           TEXT NOT NULL,
    session_id     TEXT,
    host_id        TEXT,
    status         TEXT NOT NULL CHECK (status IN ('active', 'blocked', 'done', 'dropped')),
    decisions      TEXT NOT NULL,
    prs            TEXT NOT NULL,
    open_questions TEXT NOT NULL,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL,
    CHECK ((session_id IS NULL) = (host_id IS NULL))
) STRICT;
CREATE INDEX ledger_entries_person ON ledger_entries (person_id);

CREATE TABLE personal_facts (
    fact_id    TEXT NOT NULL PRIMARY KEY,
    person_id  TEXT NOT NULL,
    text       TEXT NOT NULL,
    learned_at TEXT NOT NULL
) STRICT;
CREATE INDEX personal_facts_person ON personal_facts (person_id);
",
    // What the hub keeps for each person's agent across its own restarts: notes not
    // delivered yet (`message` is the note's `AgentMessage` as JSON), the chat thread each
    // piece of work was started from, and the thread the person wrote in last (`link` is a
    // `ThreadLink` as JSON, held by the bot of `host_id`).
    "
CREATE TABLE agent_notes (
    person_id  TEXT NOT NULL,
    message_id TEXT NOT NULL,
    text       TEXT NOT NULL,
    message    TEXT NOT NULL,
    PRIMARY KEY (person_id, message_id)
) STRICT;

CREATE TABLE agent_work_threads (
    person_id  TEXT NOT NULL,
    session_id TEXT NOT NULL,
    host_id    TEXT NOT NULL,
    link       TEXT NOT NULL,
    PRIMARY KEY (person_id, session_id)
) STRICT;

CREATE TABLE agent_last_threads (
    person_id TEXT NOT NULL PRIMARY KEY,
    host_id   TEXT NOT NULL,
    link      TEXT NOT NULL
) STRICT;
",
    // P39.13: machines run the hub's work by their own 24/7 mark, not ticked in the Scheduled
    // jobs integration; the personal agent is an integration of its own, on while its row
    // is there.
    "
DROP TABLE scheduled_jobs_hosts;

CREATE TABLE personal_agent_integration (
    id INTEGER NOT NULL PRIMARY KEY CHECK (id = 1)
) STRICT;
",
    // Basecamp and Jira tasks (P42). A hub work run is a job's or a tracker task's, so
    // `schedule_runs` is rebuilt with `schedule_id` optional and the task's tracker, id and URL
    // beside it: exactly one of the two is set.
    //
    // Each tracker's integration is on since `enabled_at` (no row: off); its tasks run on the
    // machines marked 24/7, as scheduled runs do. `tracker_connections` holds the hub's connections to a tracker:
    // each person's own (`project` 0) and at most one project connection (`project` 1, its
    // `person_id` the owner who made it). The tokens are hub secrets, named by `secret` as a
    // `SecretRef` (`set/name`); this table holds no token. `task_settings` and
    // `task_sources` are a herder project's (no row: the defaults); a tracker project is
    // keyed once, so it feeds one herder project. `picked_tasks` is every task auto pickup
    // took, so it never takes one twice; `task_runs` is what each task run runs, so a
    // takeover runs the same.
    "
CREATE TABLE schedule_runs_new (
    run_id      TEXT NOT NULL PRIMARY KEY,
    schedule_id TEXT,
    tracker     TEXT CHECK (tracker IN ('basecamp', 'jira')),
    task_id     TEXT,
    task_url    TEXT,
    fired_at    TEXT NOT NULL,
    state       TEXT NOT NULL
        CHECK (state IN ('pending', 'running', 'done', 'failed', 'skipped', 'missed')),
    host_id     TEXT,
    session_id  TEXT,
    lease_until TEXT,
    ended_at    TEXT,
    message     TEXT,
    CHECK ((schedule_id IS NULL) <> (tracker IS NULL)),
    CHECK ((tracker IS NULL) = (task_id IS NULL) AND (tracker IS NULL) = (task_url IS NULL))
) STRICT;
INSERT INTO schedule_runs_new (run_id, schedule_id, fired_at, state, host_id, session_id,
        lease_until, ended_at, message)
    SELECT run_id, schedule_id, fired_at, state, host_id, session_id, lease_until, ended_at,
        message
    FROM schedule_runs ORDER BY rowid;
DROP TABLE schedule_runs;
ALTER TABLE schedule_runs_new RENAME TO schedule_runs;
CREATE INDEX schedule_runs_schedule ON schedule_runs (schedule_id);
CREATE INDEX schedule_runs_task ON schedule_runs (tracker, task_id) WHERE tracker IS NOT NULL;
CREATE INDEX schedule_runs_active ON schedule_runs (state)
    WHERE state IN ('pending', 'running');

CREATE TABLE tracker_integrations (
    tracker    TEXT NOT NULL PRIMARY KEY CHECK (tracker IN ('basecamp', 'jira')),
    enabled_at TEXT NOT NULL
) STRICT;

CREATE TABLE tracker_connections (
    tracker      TEXT    NOT NULL CHECK (tracker IN ('basecamp', 'jira')),
    project      INTEGER NOT NULL CHECK (project IN (0, 1)),
    person_id    TEXT    NOT NULL,
    method       TEXT    NOT NULL CHECK (method IN ('oauth', 'api_token')),
    secret       TEXT    NOT NULL,
    account_id   TEXT    NOT NULL,
    account_name TEXT    NOT NULL,
    site         TEXT    NOT NULL,
    connected_at TEXT    NOT NULL,
    error        TEXT,
    PRIMARY KEY (tracker, project, person_id)
) STRICT;
CREATE UNIQUE INDEX tracker_connections_project ON tracker_connections (tracker)
    WHERE project = 1;

CREATE TABLE task_settings (
    project_id TEXT    NOT NULL PRIMARY KEY,
    template   TEXT,
    at_once    INTEGER NOT NULL CHECK (at_once > 0),
    provider   TEXT,
    model      TEXT,
    account_id TEXT,
    permission TEXT    NOT NULL
) STRICT;

CREATE TABLE task_sources (
    tracker         TEXT NOT NULL CHECK (tracker IN ('basecamp', 'jira')),
    tracker_project TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    name            TEXT NOT NULL,
    filter          TEXT,
    filter_name     TEXT,
    PRIMARY KEY (tracker, tracker_project)
) STRICT;
CREATE INDEX task_sources_project ON task_sources (project_id);

CREATE TABLE picked_tasks (
    tracker         TEXT NOT NULL CHECK (tracker IN ('basecamp', 'jira')),
    task_id         TEXT NOT NULL,
    tracker_project TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    url             TEXT NOT NULL,
    title           TEXT NOT NULL,
    picked_up_at    TEXT NOT NULL,
    PRIMARY KEY (tracker, task_id)
) STRICT;

CREATE TABLE task_runs (
    run_id     TEXT    NOT NULL PRIMARY KEY,
    project_id TEXT    NOT NULL,
    title      TEXT    NOT NULL,
    prompt     TEXT    NOT NULL,
    provider   TEXT,
    model      TEXT,
    account_id TEXT,
    permission TEXT    NOT NULL,
    person_id  TEXT    NOT NULL,
    by_hand    INTEGER NOT NULL,
    retry_of   TEXT,
    pr_url     TEXT
) STRICT;
",
    // Skills on the hub (#1313): the library every linked machine has.
    "
CREATE TABLE skills (
    name       TEXT NOT NULL PRIMARY KEY,
    files      TEXT NOT NULL,
    enabled    INTEGER NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
",
];

/// Leaves out copies of sessions another host recovered; `s` is the `sessions` row.
const CURRENT: &str = "NOT EXISTS (SELECT 1 FROM recovered r
                       WHERE r.host_id = s.host_id AND r.session_id = s.session_id)";

/// Every host with its latest name, sessions and image bytes; each device it replicated from
/// has a row.
const HOSTS: &str = "SELECT host_id, host_name, seen_at, attachments_cap,
       (SELECT COUNT(*) FROM sessions s WHERE s.host_id = h.host_id),
       (SELECT COALESCE(SUM(size), 0) FROM attachments a WHERE a.host_id = h.host_id)
     FROM hosts h WHERE seen_at = (SELECT MAX(seen_at) FROM hosts WHERE host_id = h.host_id)
     GROUP BY host_id ORDER BY host_id";

/// The hosts other than `?1` that hold a copy of session `?2` not recovered yet. Only hosts
/// that replicated here can hold one, so each is looked up by key: the journals are never
/// scanned for the session.
const OTHER_COPIES: &str = "SELECT host_id FROM sessions WHERE session_id = ?2 AND host_id != ?1
     UNION SELECT DISTINCT h.host_id FROM hosts h WHERE h.host_id != ?1
       AND EXISTS (SELECT 1 FROM events e WHERE e.host_id = h.host_id AND e.session_id = ?2)
     EXCEPT SELECT host_id FROM recovered WHERE session_id = ?2";

/// Each session's host and newest event, by its last seq: `at` is text, whose order is not
/// the time's. A session's seqs run from 1 without a gap, so its last seq is its count. The
/// cross join keeps the sessions outermost, so the journals are only looked up by key.
const NEWEST_EVENTS: &str = "SELECT s.host_id, e.seq, e.at FROM sessions s
     CROSS JOIN events e ON e.host_id = s.host_id AND e.session_id = s.session_id
     WHERE e.seq = (SELECT MAX(seq) FROM events m
                    WHERE m.host_id = s.host_id AND m.session_id = s.session_id)";

/// Host `?1`'s images, oldest first, with their sizes.
const HELD_IMAGES: &str = "SELECT rowid, size FROM attachments WHERE host_id = ?1 ORDER BY rowid";

/// Every current session's summary, host, last seq and the body of its latest event that set
/// its account: `session_created`, `account_switched` or `provider_switched`. That event is
/// looked up by type: walking the journal back by seq to it instead, as SQLite chooses on its
/// own to skip a sort, reads every event the hub holds.
const FLEET: &str = "SELECT s.summary, s.host_id,
       (SELECT MAX(seq) FROM events e
        WHERE e.host_id = s.host_id AND e.session_id = s.session_id),
       (SELECT body FROM events e INDEXED BY events_type
        WHERE e.host_id = s.host_id AND e.session_id = s.session_id
          AND e.event_type IN ('session_created', 'account_switched', 'provider_switched')
        ORDER BY seq DESC LIMIT 1)
     FROM sessions s
     WHERE NOT EXISTS (SELECT 1 FROM recovered r
                       WHERE r.host_id = s.host_id AND r.session_id = s.session_id)
     ORDER BY s.session_id, s.host_id";

/// A host that replicated here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRecord {
    /// The host.
    pub host_id: HostId,
    /// Its display name, as its latest hello gave it.
    pub host_name: String,
    /// When it was last heard from.
    pub seen_at: Timestamp,
    /// Most bytes of its images kept, as its latest hello gave it; `None` when it backs up
    /// no images.
    pub attachments_cap: Option<u64>,
    /// Its sessions held here.
    pub sessions: u32,
    /// Bytes of its images held here.
    pub attachment_bytes: u64,
}

/// What became of an image a host sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// Kept, after evicting this many of the host's oldest images to stay within its cap;
    /// also for a re-send of one held already.
    Stored {
        /// Images evicted.
        evicted: usize,
    },
    /// Not kept: the host backs up no images.
    Off,
    /// Not kept: the image alone is bigger than the host's cap.
    OverCap,
}

/// The account of a stored event body that sets one.
#[derive(serde::Deserialize)]
struct AccountOf {
    account_id: AccountId,
}

/// What became of a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Every event up to this seq is durable.
    Acked(Seq),
    /// The batch changed nothing; the hub holds events up to `held`.
    Rejected {
        /// Last seq the hub holds.
        held: Seq,
        /// Why.
        reason: RejectReason,
    },
}

/// A batch or attachment that breaks the protocol's rules; the connection fails with a bad
/// request.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct BadBatch(&'static str);

/// Everything that can go wrong in the hub's database.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// SQLite failed, or a stored value could not be read back.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A value could not be encoded.
    #[error("cannot encode: {0}")]
    Encode(#[from] serde_json::Error),
    /// The database was written by a newer herder.
    #[error("hub schema version {0} is newer than this build supports")]
    TooNew(u32),
    /// The batch or attachment is malformed.
    #[error(transparent)]
    BadBatch(#[from] BadBatch),
}

/// Result of a hub store operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The hub's database.
#[derive(Debug)]
pub struct HubStore {
    conn: Connection,
    path: PathBuf,
}

impl HubStore {
    /// Opens or creates the database at `path`; the parent directory must exist.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        let mut conn = Connection::open(&path)?;
        conn.pragma_update(None, "journal_mode", "wal")?;
        // An ack promises the events are durable, as the host's own journal does.
        conn.pragma_update(None, "synchronous", "FULL")?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let version = MIGRATIONS.len() as u32;
        if found > version {
            return Err(Error::TooNew(found));
        }
        for sql in &MIGRATIONS[found as usize..] {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        Ok(Self { conn, path })
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records that `device` replicates as `host`, keeping at most `attachments_cap` bytes
    /// of its images, unless another device that is still `paired` already does; returns
    /// whether it may. A lower cap evicts the host's oldest images at once; with none, the
    /// images held stay until the host is forgotten.
    pub fn bind(
        &mut self,
        device: &DeviceId,
        host: &HostId,
        host_name: &str,
        attachments_cap: Option<u64>,
        paired: &[DeviceId],
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bound: Option<String> = tx
            .query_row(
                "SELECT host_id FROM hosts WHERE device_id = ?1",
                [device.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        match bound {
            Some(bound) if bound != host.as_str() => return Ok(false),
            Some(_) => {}
            None => {
                let mut others = tx.prepare("SELECT device_id FROM hosts WHERE host_id = ?1")?;
                let others = others
                    .query_map([host.as_str()], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if others
                    .iter()
                    .any(|other| paired.iter().any(|p| p.as_str() == other))
                {
                    return Ok(false);
                }
            }
        }
        tx.execute(
            "INSERT INTO hosts (device_id, host_id, host_name, seen_at, attachments_cap)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (device_id) DO UPDATE SET host_name = ?3, seen_at = ?4,
               attachments_cap = ?5",
            params![
                device.as_str(),
                host.as_str(),
                host_name,
                SqlTime(Timestamp::now()),
                attachments_cap
            ],
        )?;
        if let Some(cap) = attachments_cap {
            evict(&tx, host, cap, 0)?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Every host that ever replicated here, with its latest name and what it takes here,
    /// ordered by host id.
    pub fn hosts(&self) -> Result<Vec<HostRecord>> {
        let mut stmt = self.conn.prepare_cached(HOSTS)?;
        let rows = stmt.query_map([], |row| {
            Ok(HostRecord {
                host_id: HostId::new(row.get::<_, String>(0)?),
                host_name: row.get(1)?,
                seen_at: row.get::<_, SqlTime>(2)?.0,
                attachments_cap: row.get(3)?,
                sessions: row.get(4)?,
                attachment_bytes: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every device that ever replicated here as a host.
    pub fn host_devices(&self) -> Result<Vec<DeviceId>> {
        let mut stmt = self.conn.prepare_cached("SELECT device_id FROM hosts")?;
        let rows = stmt.query_map([], |row| Ok(DeviceId::new(row.get::<_, String>(0)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The host `device` replicates here as, if it ever did.
    pub fn host_of_device(&self, device: &DeviceId) -> Result<Option<HostId>> {
        let host = self
            .conn
            .prepare_cached("SELECT host_id FROM hosts WHERE device_id = ?1")?
            .query_row([device.as_str()], |row| row.get::<_, String>(0))
            .optional()?;
        Ok(host.map(HostId::new))
    }

    /// Every device that ever replicated here as `host`.
    pub fn devices_of(&self, host: &HostId) -> Result<Vec<DeviceId>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT device_id FROM hosts WHERE host_id = ?1")?;
        let rows = stmt.query_map([host.as_str()], |row| {
            Ok(DeviceId::new(row.get::<_, String>(0)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Records that the host replicating from `device` was last heard from `at`.
    pub fn seen(&mut self, device: &DeviceId, at: Timestamp) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE hosts SET seen_at = ?2 WHERE device_id = ?1")?
            .execute(params![device.as_str(), SqlTime(at)])?;
        Ok(())
    }

    /// Every replicated session of every host as clients list it, ordered by session id. `head_seq` is the last seq held here; a session is listed
    /// once its creation is held.
    pub fn fleet(&self) -> Result<Vec<SessionHead>> {
        let mut stmt = self.conn.prepare_cached(FLEET)?;
        let rows = stmt.query_map([], |row| {
            let summary: String = row.get(0)?;
            let summary: SessionSummary = serde_json::from_str(&summary).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(0, Type::Text, err.into())
            })?;
            let account = row
                .get::<_, Option<String>>(3)?
                .map(|body| serde_json::from_str::<AccountOf>(&body))
                .transpose()
                .map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(3, Type::Text, err.into())
                })?;
            let host = HostId::new(row.get::<_, String>(1)?);
            Ok((summary, host, row.get::<_, Option<Seq>>(2)?, account))
        })?;
        let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        // A refresh holds the hub store. Count children once instead of scanning the
        // entire fleet for every parent while control requests wait for the same lock.
        let mut need_you = BTreeMap::new();
        for (child, ..) in &rows {
            if let Some(parent) = &child.parent
                && matches!(
                    child.status,
                    SessionStatus::NeedsYou | SessionStatus::NeedsLogin
                )
            {
                *need_you.entry(parent).or_insert(0_u32) += 1;
            }
        }
        Ok(rows
            .iter()
            .filter_map(|(summary, host, head, account)| {
                Some(SessionHead {
                    session_id: summary.session_id.clone(),
                    host_id: Some(host.clone()),
                    head_seq: (*head)?,
                    status: summary.status,
                    parent: summary.parent.clone(),
                    parent_host: summary.parent_host.clone(),
                    task: summary.task.clone(),
                    title: summary.title.clone(),
                    summary: summary.summary.clone(),
                    project_id: (!summary.chat).then(|| summary.project_id.clone()),
                    chat: summary.chat,
                    account_id: account.as_ref()?.account_id.clone(),
                    children_need_you: need_you
                        .get(&summary.session_id)
                        .copied()
                        .unwrap_or_default(),
                    queue: Vec::new(),
                    threads: Vec::new(),
                    origin: summary.origin.clone(),
                    personal_agent: summary.personal_agent.clone(),
                    schedule_run: summary.schedule_run.clone(),
                })
            })
            .collect())
    }

    /// What the hub holds, in total and of every host that ever replicated here, ordered by
    /// host id. Lags are left out: the store does not know them.
    pub fn status(&self) -> Result<HubStatus> {
        let mut hosts: BTreeMap<HostId, HostReplication> = self
            .hosts()?
            .into_iter()
            .map(|host| {
                let replication = HostReplication {
                    host_id: host.host_id.clone(),
                    sessions: 0,
                    events: 0,
                    last_event_at: None,
                    lag_ms: None,
                };
                (host.host_id, replication)
            })
            .collect();
        let mut stmt = self.conn.prepare_cached(NEWEST_EVENTS)?;
        let rows = stmt.query_map([], |row| {
            Ok((
                HostId::new(row.get::<_, String>(0)?),
                row.get::<_, u64>(1)?,
                row.get::<_, SqlTime>(2)?.0,
            ))
        })?;
        for row in rows {
            let (host, events, at) = row?;
            if let Some(host) = hosts.get_mut(&host) {
                host.events += events;
                host.last_event_at = host.last_event_at.max(Some(at));
            }
        }
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT host_id, COUNT(*) FROM sessions s WHERE {CURRENT} GROUP BY host_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((HostId::new(row.get::<_, String>(0)?), row.get::<_, u64>(1)?))
        })?;
        for row in rows {
            let (host, sessions) = row?;
            if let Some(host) = hosts.get_mut(&host) {
                host.sessions = sessions;
            }
        }
        let pages: u64 = self
            .conn
            .pragma_query_value(None, "page_count", |row| row.get(0))?;
        let page_size: u64 = self
            .conn
            .pragma_query_value(None, "page_size", |row| row.get(0))?;
        let hosts: Vec<HostReplication> = hosts.into_values().collect();
        Ok(HubStatus {
            sessions: hosts.iter().map(|host| host.sessions).sum(),
            events: hosts.iter().map(|host| host.events).sum(),
            storage_bytes: pages * page_size,
            hosts,
        })
    }

    /// The host that has `session` now, if it is held here.
    pub fn host_of(&self, session: &SessionId) -> Result<Option<HostId>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT host_id FROM sessions s WHERE session_id = ?1 AND {CURRENT} LIMIT 1"
            ))?
            .query_row([session.as_str()], |row| row.get::<_, String>(0))
            .optional()?
            .map(HostId::new))
    }

    /// Records that `host` has `session` now: when other hosts hold copies not recovered yet,
    /// `host` recovered it from them, and they are marked so. Returns those hosts. Nothing
    /// changes when `host`'s own copy is a recovered one: a session never moves back.
    pub fn claim(&mut self, host: &HostId, session: &SessionId) -> Result<Vec<HostId>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (host_id, session_id) = (host.as_str(), session.as_str());
        let superseded = tx
            .prepare_cached("SELECT 1 FROM recovered WHERE host_id = ?1 AND session_id = ?2")?
            .exists([host_id, session_id])?;
        if superseded {
            return Ok(Vec::new());
        }
        let others = tx
            .prepare_cached(OTHER_COPIES)?
            .query_map([host_id, session_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let now = Timestamp::now();
        for other in &others {
            tx.prepare_cached(
                "INSERT INTO recovered (host_id, session_id, to_host, at) VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![other, session_id, host_id, SqlTime(now)])?;
        }
        tx.commit()?;
        Ok(others.into_iter().map(HostId::new).collect())
    }

    /// The host that recovered `host`'s copy of `session`, if one did.
    pub fn recovered_to(&self, host: &HostId, session: &SessionId) -> Result<Option<HostId>> {
        Ok(self
            .conn
            .prepare_cached("SELECT to_host FROM recovered WHERE host_id = ?1 AND session_id = ?2")?
            .query_row([host.as_str(), session.as_str()], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
            .map(HostId::new))
    }

    /// For every session of `host` held here, the last seq held, ordered by session id; for
    /// one dropped as archived, the last seq it held then.
    pub fn cursors(&self, host: &HostId) -> Result<Vec<Cursor>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT session_id, MAX(seq) FROM events WHERE host_id = ?1 GROUP BY session_id
             UNION ALL SELECT session_id, seq FROM pruned WHERE host_id = ?1
             ORDER BY session_id",
        )?;
        let rows = stmt.query_map([host.as_str()], |row| {
            Ok(Cursor {
                session_id: SessionId::new(row.get::<_, String>(0)?),
                after_seq: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Replaces what the fleet index holds for one session of `host`. A session dropped as
    /// archived stays dropped while it is archived; once it is not, it is taken back, and its
    /// next batch, finding nothing held, has the host send it again from the start.
    pub fn put_summary(&mut self, host: &HostId, summary: &SessionSummary) -> Result<()> {
        let key = [host.as_str(), summary.session_id.as_str()];
        if self.pruned(key)?.is_some() {
            if summary.status == SessionStatus::Archived {
                return Ok(());
            }
            self.conn
                .prepare_cached("DELETE FROM pruned WHERE host_id = ?1 AND session_id = ?2")?
                .execute(key)?;
        }
        self.conn
            .prepare_cached(
                "INSERT INTO sessions (host_id, session_id, summary) VALUES (?1, ?2, ?3)
                 ON CONFLICT (host_id, session_id) DO UPDATE SET summary = ?3",
            )?
            .execute(params![
                host.as_str(),
                summary.session_id.as_str(),
                serde_json::to_string(summary)?
            ])?;
        Ok(())
    }

    /// The fleet index of `host`, ordered by session id.
    pub fn summaries(&self, host: &HostId) -> Result<Vec<SessionSummary>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT summary FROM sessions WHERE host_id = ?1 ORDER BY session_id",
        )?;
        let rows = stmt.query_map([host.as_str()], |row| {
            let text: String = row.get(0)?;
            serde_json::from_str(&text)
                .map_err(|err| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, err.into()))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every session of the fleet index where it is now, with its host: a session another
    /// host recovered is left out of the host it left. Ordered by host, then session id.
    pub fn index(&self) -> Result<Vec<(HostId, SessionSummary)>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT host_id, summary FROM sessions s WHERE {CURRENT} ORDER BY host_id, session_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            let host = HostId::new(row.get::<_, String>(0)?);
            let text: String = row.get(1)?;
            let summary = serde_json::from_str(&text).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(1, Type::Text, err.into())
            })?;
            Ok((host, summary))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// What the fleet index holds for `host`'s `session`, if anything.
    pub fn summary(&self, host: &HostId, session: &SessionId) -> Result<Option<SessionSummary>> {
        let text: Option<String> = self
            .conn
            .prepare_cached("SELECT summary FROM sessions WHERE host_id = ?1 AND session_id = ?2")?
            .query_row([host.as_str(), session.as_str()], |row| row.get(0))
            .optional()?;
        Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
    }

    /// The last seq held of `host`'s `session`, as its cursor gives it: for one dropped as
    /// archived, the seq it was dropped at; 0 when none is held.
    pub fn held(&self, host: &HostId, session: &SessionId) -> Result<Seq> {
        let key = [host.as_str(), session.as_str()];
        if let Some(seq) = self.pruned(key)? {
            return Ok(seq);
        }
        Ok(self
            .conn
            .prepare_cached("SELECT MAX(seq) FROM events WHERE host_id = ?1 AND session_id = ?2")?
            .query_row(key, |row| row.get::<_, Option<Seq>>(0))?
            .unwrap_or(0))
    }

    /// Up to `limit` events of `host`'s `session` after `after_seq`, oldest first.
    pub fn records(
        &self,
        host: &HostId,
        session: &SessionId,
        after_seq: Seq,
        limit: usize,
    ) -> Result<Vec<JournalRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, at, by, body FROM events
             WHERE host_id = ?1 AND session_id = ?2 AND seq > ?3 ORDER BY seq LIMIT ?4",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let after = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let rows = stmt.query_map(
            params![host.as_str(), session.as_str(), after, limit],
            |row| {
                let body: String = row.get(3)?;
                let body = serde_json::from_str(&body)
                    .and_then(RawEventBody::from_value)
                    .map_err(|err| {
                        rusqlite::Error::FromSqlConversionFailure(3, Type::Text, err.into())
                    })?;
                Ok(JournalRecord {
                    seq: row.get(0)?,
                    at: row.get::<_, SqlTime>(1)?.0,
                    by: row.get::<_, Option<String>>(2)?.map(UserId::new),
                    body,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The seq `host`'s session `key` was dropped at, if it was dropped as archived.
    fn pruned(&self, key: [&str; 2]) -> Result<Option<Seq>> {
        Ok(self
            .conn
            .prepare_cached("SELECT seq FROM pruned WHERE host_id = ?1 AND session_id = ?2")?
            .query_row(key, |row| row.get(0))
            .optional()?)
    }

    /// Keeps an image of `host`'s session durably, within `cap` bytes of the host's images:
    /// the oldest are evicted to make room. Without a cap, or bigger than it, the image is
    /// not kept. A re-send with the same bytes changes nothing; one with other bytes under
    /// the same id is malformed.
    pub fn put_attachment(
        &mut self,
        host: &HostId,
        image: &AttachmentData,
        cap: Option<u64>,
    ) -> Result<Kept> {
        let attachment = &image.attachment;
        let data = &image.data.0;
        let max = if attachment.media_type == FILE_MEDIA_TYPE {
            MAX_FILE_BYTES
        } else if IMAGE_MEDIA_TYPES.contains(&attachment.media_type.as_str()) {
            MAX_IMAGE_BYTES
        } else {
            return Err(
                BadBatch("an attachment's media type is neither an image's nor a file's").into(),
            );
        };
        if attachment.size != data.len() as u64 || data.len() > max {
            return Err(
                BadBatch("an attachment's size is not that of its bytes, or too big").into(),
            );
        }
        let Some(cap) = cap else {
            return Ok(Kept::Off);
        };
        if attachment.size > cap {
            return Ok(Kept::OverCap);
        }
        let sha256 = Sha256::digest(data).to_vec();
        let key = [
            host.as_str(),
            image.session_id.as_str(),
            attachment.attachment_id.as_str(),
        ];
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held: Option<(String, Vec<u8>)> = tx
            .prepare_cached(
                "SELECT media_type, sha256 FROM attachments
                 WHERE host_id = ?1 AND session_id = ?2 AND attachment_id = ?3",
            )?
            .query_row(key, |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        match held {
            Some((media_type, held)) if media_type == attachment.media_type && held == sha256 => {
                return Ok(Kept::Stored { evicted: 0 });
            }
            Some(_) => {
                return Err(
                    BadBatch("an attachment differs from the one held under its id").into(),
                );
            }
            None => {}
        }
        let evicted = evict(&tx, host, cap, attachment.size)?;
        tx.prepare_cached(
            "INSERT INTO attachments
               (host_id, session_id, attachment_id, media_type, sha256, data, size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            key[0],
            key[1],
            key[2],
            attachment.media_type,
            sha256,
            data,
            attachment.size
        ])?;
        tx.commit()?;
        Ok(Kept::Stored { evicted })
    }

    /// The image `attachment_id` of `host`'s `session`, if it is held here.
    pub fn attachment(
        &self,
        host: &HostId,
        session: &SessionId,
        attachment_id: &AttachmentId,
    ) -> Result<Option<Image>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT media_type, data FROM attachments
                 WHERE host_id = ?1 AND session_id = ?2 AND attachment_id = ?3",
            )?
            .query_row(
                [host.as_str(), session.as_str(), attachment_id.as_str()],
                |row| {
                    Ok(Image {
                        media_type: row.get(0)?,
                        data: Bytes(row.get(1)?),
                    })
                },
            )
            .optional()?)
    }

    /// The file name of the artifact `attachment_id` that `host`'s `session` published, if it
    /// published one.
    pub fn artifact_name(
        &self,
        host: &HostId,
        session: &SessionId,
        attachment_id: &AttachmentId,
    ) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT body FROM events
             WHERE host_id = ?1 AND session_id = ?2 AND event_type = 'artifact_published'",
        )?;
        let mut rows = stmt.query([host.as_str(), session.as_str()])?;
        while let Some(row) = rows.next()? {
            let body: String = row.get(0)?;
            if let Ok(EventBody::ArtifactPublished { attachment, .. }) = serde_json::from_str(&body)
                && attachment.attachment_id == *attachment_id
            {
                return Ok(attachment.name);
            }
        }
        Ok(None)
    }

    /// Stores a batch of `host`'s events in one transaction: skips the ones already held when
    /// they are equal, rejects it whole on a gap or a conflict.
    pub fn append(&mut self, host: &HostId, batch: &Batch) -> Result<Outcome> {
        let Some(first) = batch.events.first().map(|e| e.seq) else {
            return Err(BadBatch("a batch holds at least one event").into());
        };
        let consecutive = batch
            .events
            .iter()
            .map(|e| e.seq)
            .eq(first..first + batch.events.len() as Seq);
        if first == 0 || !consecutive {
            return Err(BadBatch("a batch's seqs are consecutive, from 1 on").into());
        }
        if batch.events.len() > MAX_BATCH_EVENTS {
            return Err(BadBatch("a batch holds at most 256 events").into());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (host_id, session_id) = (host.as_str(), batch.session_id.as_str());
        let last = first + batch.events.len() as Seq - 1;
        let pruned: Option<Seq> = tx
            .prepare_cached("SELECT seq FROM pruned WHERE host_id = ?1 AND session_id = ?2")?
            .query_row([host_id, session_id], |row| row.get(0))
            .optional()?;
        if let Some(held) = pruned {
            // Dropped as archived: what an archived session still gets is not kept either.
            if first > held + 1 {
                return Ok(Outcome::Rejected {
                    held,
                    reason: RejectReason::Gap,
                });
            }
            let held = held.max(last);
            tx.prepare_cached("UPDATE pruned SET seq = ?3 WHERE host_id = ?1 AND session_id = ?2")?
                .execute(params![host_id, session_id, held])?;
            tx.commit()?;
            return Ok(Outcome::Acked(held));
        }
        let held: Seq = tx
            .prepare_cached("SELECT MAX(seq) FROM events WHERE host_id = ?1 AND session_id = ?2")?
            .query_row([host_id, session_id], |row| row.get::<_, Option<Seq>>(0))?
            .unwrap_or(0);
        if first > held + 1 {
            return Ok(Outcome::Rejected {
                held,
                reason: RejectReason::Gap,
            });
        }
        let (resent, new) = batch
            .events
            .split_at(((held + 1 - first) as usize).min(batch.events.len()));
        {
            let mut select = tx.prepare_cached(
                "SELECT at, by, body FROM events
                 WHERE host_id = ?1 AND session_id = ?2 AND seq = ?3",
            )?;
            for record in resent {
                let (SqlTime(at), by, body): (SqlTime, Option<String>, String) = select
                    .query_row(params![host_id, session_id, record.seq], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?;
                let body: serde_json::Value = serde_json::from_str(&body)?;
                let same = at == record.at
                    && by.as_deref() == record.by.as_ref().map(UserId::as_str)
                    && body.as_object() == Some(record.body.as_json());
                if !same {
                    return Ok(Outcome::Rejected {
                        held,
                        reason: RejectReason::Conflict,
                    });
                }
            }
            let mut insert = tx.prepare_cached(
                "INSERT INTO events (host_id, session_id, seq, at, by, event_type, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for record in new {
                insert.execute(params![
                    host_id,
                    session_id,
                    record.seq,
                    SqlTime(record.at),
                    record.by.as_ref().map(UserId::as_str),
                    record.body.event_type(),
                    serde_json::to_string(record.body.as_json())?,
                ])?;
            }
        }
        tx.commit()?;
        Ok(Outcome::Acked(held.max(last)))
    }

    /// Drops every session of the `online` hosts that is archived and had no event since
    /// `before`, with its journal and images, leaving a tombstone at the seq it held. Hosts
    /// not online keep everything: a dead host's sessions go only when it is forgotten.
    /// Returns the sessions dropped.
    pub fn prune(
        &mut self,
        online: &[HostId],
        before: Timestamp,
    ) -> Result<Vec<(HostId, SessionId)>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut dropped = Vec::new();
        for host in online {
            let summaries = tx
                .prepare_cached("SELECT summary FROM sessions WHERE host_id = ?1")?
                .query_map([host.as_str()], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for summary in summaries {
                let summary: SessionSummary = serde_json::from_str(&summary)?;
                if summary.status != SessionStatus::Archived || summary.updated_at >= before {
                    continue;
                }
                let key = [host.as_str(), summary.session_id.as_str()];
                let held: Seq = tx
                    .prepare_cached(
                        "SELECT COALESCE(MAX(seq), 0) FROM events
                         WHERE host_id = ?1 AND session_id = ?2",
                    )?
                    .query_row(key, |row| row.get(0))?;
                for table in ["events", "attachments", "sessions", "recovered"] {
                    tx.prepare_cached(&format!(
                        "DELETE FROM {table} WHERE host_id = ?1 AND session_id = ?2"
                    ))?
                    .execute(key)?;
                }
                tx.prepare_cached(
                    "INSERT INTO pruned (host_id, session_id, seq) VALUES (?1, ?2, ?3)",
                )?
                .execute(params![key[0], key[1], held])?;
                dropped.push((host.clone(), summary.session_id));
            }
        }
        tx.commit()?;
        Ok(dropped)
    }

    /// Drops `host` and everything it replicated: its journals, images and tombstones, and
    /// the record that it recovered sessions from other hosts, whose copies show again.
    /// Returns how many of its sessions were held.
    pub fn forget(&mut self, host: &HostId) -> Result<u32> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let sessions: u32 = tx
            .prepare_cached("SELECT COUNT(*) FROM sessions WHERE host_id = ?1")?
            .query_row([host.as_str()], |row| row.get(0))?;
        for table in [
            "events",
            "attachments",
            "sessions",
            "recovered",
            "pruned",
            "hosts",
            "secret_grants",
        ] {
            tx.prepare_cached(&format!("DELETE FROM {table} WHERE host_id = ?1"))?
                .execute([host.as_str()])?;
        }
        tx.prepare_cached("DELETE FROM recovered WHERE to_host = ?1")?
            .execute([host.as_str()])?;
        tx.commit()?;
        Ok(sessions)
    }
}

/// Evicts `host`'s oldest images until `incoming` more bytes fit within `cap`; returns how
/// many went.
fn evict(tx: &rusqlite::Transaction<'_>, host: &HostId, cap: u64, incoming: u64) -> Result<usize> {
    let held = tx
        .prepare_cached(HELD_IMAGES)?
        .query_map([host.as_str()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, u64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut total: u64 = held.iter().map(|(_, size)| size).sum::<u64>() + incoming;
    let mut evicted = 0;
    for (rowid, size) in held {
        if total <= cap {
            break;
        }
        tx.prepare_cached("DELETE FROM attachments WHERE rowid = ?1")?
            .execute([rowid])?;
        total -= size;
        evicted += 1;
    }
    Ok(evicted)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cap no test image comes near.
    const CAP: Option<u64> = Some(1 << 30);

    fn record(seq: Seq, text: &str) -> JournalRecord {
        JournalRecord {
            seq,
            at: "2027-01-15T08:00:00Z".parse().unwrap(),
            by: None,
            body: RawEventBody::from_value(serde_json::json!({"type": "note", "text": text}))
                .unwrap(),
        }
    }

    fn batch(records: Vec<JournalRecord>) -> Batch {
        Batch {
            session_id: SessionId::new("s1"),
            events: records,
        }
    }

    #[test]
    fn batches_append_resend_and_reject() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let host = HostId::new("h1");
        let first = batch(vec![record(1, "a"), record(2, "b")]);
        assert_eq!(store.append(&host, &first).unwrap(), Outcome::Acked(2));
        // A re-send of what is held, plus one new event.
        let overlap = batch(vec![record(2, "b"), record(3, "c")]);
        assert_eq!(store.append(&host, &overlap).unwrap(), Outcome::Acked(3));
        assert_eq!(store.append(&host, &first).unwrap(), Outcome::Acked(3));
        let gap = batch(vec![record(5, "e")]);
        assert_eq!(
            store.append(&host, &gap).unwrap(),
            Outcome::Rejected {
                held: 3,
                reason: RejectReason::Gap
            }
        );
        let conflict = batch(vec![record(3, "x"), record(4, "d")]);
        assert_eq!(
            store.append(&host, &conflict).unwrap(),
            Outcome::Rejected {
                held: 3,
                reason: RejectReason::Conflict
            }
        );
        assert!(matches!(
            store.append(&host, &batch(vec![record(4, "d"), record(6, "f")])),
            Err(Error::BadBatch(_))
        ));
        let held = store.records(&host, &SessionId::new("s1"), 0, 10).unwrap();
        assert_eq!(held, [record(1, "a"), record(2, "b"), record(3, "c")]);
        assert_eq!(
            store.cursors(&host).unwrap(),
            [Cursor {
                session_id: SessionId::new("s1"),
                after_seq: 3
            }]
        );
        assert!(store.cursors(&HostId::new("h2")).unwrap().is_empty());
    }

    #[test]
    fn attachments_are_kept_once_and_refused_when_they_differ() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (host, session) = (HostId::new("h1"), SessionId::new("s1"));
        let image = |media_type: &str, data: &[u8]| AttachmentData {
            session_id: session.clone(),
            attachment: herder_protocol::Attachment {
                attachment_id: AttachmentId::new("img1"),
                media_type: media_type.into(),
                size: data.len() as u64,
                name: None,
            },
            data: Bytes(data.to_vec()),
        };
        let png = image("image/png", b"\x89PNG\r\n\x1a\nA");
        store.put_attachment(&host, &png, CAP).unwrap();
        store.put_attachment(&host, &png, CAP).unwrap();
        let held = store
            .attachment(&host, &session, &AttachmentId::new("img1"))
            .unwrap();
        assert_eq!(
            held,
            Some(Image {
                media_type: "image/png".into(),
                data: png.data.clone()
            })
        );
        let other = AttachmentId::new("img2");
        assert_eq!(store.attachment(&host, &session, &other).unwrap(), None);
        assert_eq!(
            store
                .attachment(&HostId::new("h2"), &session, &AttachmentId::new("img1"))
                .unwrap(),
            None
        );
        let refused = |store: &mut HubStore, image: AttachmentData| {
            matches!(
                store.put_attachment(&host, &image, CAP),
                Err(Error::BadBatch(_))
            )
        };
        assert!(refused(
            &mut store,
            image("image/png", b"\x89PNG\r\n\x1a\nB")
        ));
        assert!(refused(&mut store, image("image/svg+xml", b"<svg")));
        let mut wrong_size = png.clone();
        wrong_size.attachment.size += 1;
        assert!(refused(&mut store, wrong_size));

        // A file may be bigger than an image, never bigger than a file.
        let file = |id: &str, len: usize| AttachmentData {
            session_id: session.clone(),
            attachment: herder_protocol::Attachment {
                attachment_id: AttachmentId::new(id),
                media_type: FILE_MEDIA_TYPE.into(),
                size: len as u64,
                name: Some("data.bin".into()),
            },
            data: Bytes(vec![0; len]),
        };
        let big = file("file1", MAX_IMAGE_BYTES + 1);
        store.put_attachment(&host, &big, None).unwrap();
        assert!(refused(&mut store, file("file2", MAX_FILE_BYTES + 1)));
        let mut big_image = big.clone();
        big_image.attachment.media_type = "image/png".into();
        assert!(refused(&mut store, big_image));
    }

    fn summary(id: &str, parent: Option<&str>, status: SessionStatus) -> SessionSummary {
        SessionSummary {
            session_id: SessionId::new(id),
            project_id: herder_protocol::ProjectId::new("github.com/org/repo"),
            repo: "/repo".into(),
            branch: Some(format!("herder/{id}")),
            status,
            prs: Vec::new(),
            parent: parent.map(SessionId::new),
            parent_host: None,
            task: None,
            title: None,
            summary: None,
            head_seq: 1,
            updated_at: "2027-01-15T08:00:00Z".parse().unwrap(),
            chat: false,
            origin: None,
            personal_agent: None,
            schedule_run: None,
        }
    }

    fn event(seq: Seq, body: serde_json::Value) -> JournalRecord {
        JournalRecord {
            body: RawEventBody::from_value(body).unwrap(),
            ..record(seq, "")
        }
    }

    #[test]
    fn an_artifact_is_named_by_the_event_that_published_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (host, session) = (HostId::new("h1"), SessionId::new("s1"));
        let published = |id: &str, name: &str| {
            serde_json::json!({
                "type": "artifact_published", "title": "Card",
                "attachment": {
                    "attachment_id": id, "media_type": FILE_MEDIA_TYPE, "size": 3, "name": name
                }
            })
        };
        let batch = Batch {
            session_id: session.clone(),
            events: vec![
                event(1, published("a1", "App.tsx")),
                record(2, "x"),
                event(3, published("a2", "notes.md")),
            ],
        };
        store.append(&host, &batch).unwrap();
        let name = |host: &str, id: &str| {
            store
                .artifact_name(&HostId::new(host), &session, &AttachmentId::new(id))
                .unwrap()
        };
        assert_eq!(name("h1", "a1").as_deref(), Some("App.tsx"));
        assert_eq!(name("h1", "a2").as_deref(), Some("notes.md"));
        assert_eq!(name("h1", "a3"), None);
        assert_eq!(name("h2", "a1"), None);
    }

    #[test]
    fn the_fleet_lists_sessions_whose_creation_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let host = HostId::new("h1");
        let created = serde_json::json!({
            "type": "session_created", "repo": "/repo", "worktree": "/wt", "branch": "b",
            "provider": "claude", "account_id": "main", "model": "m",
            "permission_mode": "ask"
        });
        let switched = serde_json::json!({"type": "account_switched", "account_id": "other"});
        let primary = Batch {
            session_id: SessionId::new("s1"),
            events: vec![
                event(1, created.clone()),
                event(2, switched),
                record(3, "x"),
            ],
        };
        store.append(&host, &primary).unwrap();
        let child = Batch {
            session_id: SessionId::new("s2"),
            events: vec![event(1, created.clone())],
        };
        store.append(&host, &child).unwrap();
        let chat = Batch {
            session_id: SessionId::new("s4"),
            events: vec![event(1, created)],
        };
        store.append(&host, &chat).unwrap();
        store
            .put_summary(&host, &summary("s1", None, SessionStatus::Idle))
            .unwrap();
        store
            .put_summary(&host, &summary("s2", Some("s1"), SessionStatus::NeedsYou))
            .unwrap();
        // Summarised before any of its events arrived: not listed yet.
        store
            .put_summary(&host, &summary("s3", None, SessionStatus::Idle))
            .unwrap();
        // A chat a bot started, which the fleet says it did.
        let origin = herder_protocol::SessionOrigin {
            bot_id: herder_protocol::BotId::new("trash-can"),
            kind: herder_protocol::BotKind::Slack,
            by: "Ada".into(),
            place: herder_protocol::BotPlace::Direct,
        };
        let chat = SessionSummary {
            chat: true,
            origin: Some(origin.clone()),
            ..summary("s4", None, SessionStatus::Idle)
        };
        store.put_summary(&host, &chat).unwrap();

        let heads = store.fleet().unwrap();
        assert_eq!(heads.len(), 3);
        assert_eq!(
            heads
                .iter()
                .map(|head| (head.chat, head.project_id.is_some()))
                .collect::<Vec<_>>(),
            [(false, true), (false, true), (true, false)]
        );
        assert_eq!(
            heads
                .iter()
                .map(|head| head.origin.clone())
                .collect::<Vec<_>>(),
            [None, None, Some(origin)]
        );
        assert_eq!(heads[0].session_id.as_str(), "s1");
        assert_eq!(heads[0].host_id, Some(host.clone()));
        assert_eq!(heads[0].head_seq, 3);
        assert_eq!(heads[0].account_id.as_str(), "other");
        assert_eq!(heads[0].children_need_you, 1);
        assert_eq!(heads[1].account_id.as_str(), "main");
        assert_eq!(heads[1].parent.as_ref().unwrap().as_str(), "s1");
        // A child whose account needs logging in again needs the user too.
        store
            .put_summary(&host, &summary("s2", Some("s1"), SessionStatus::NeedsLogin))
            .unwrap();
        assert_eq!(store.fleet().unwrap()[0].children_need_you, 1);
        assert_eq!(store.host_of(&SessionId::new("s2")).unwrap(), Some(host));
        assert_eq!(store.host_of(&SessionId::new("nope")).unwrap(), None);
    }

    #[test]
    fn a_session_another_host_replicates_is_recovered_and_never_moves_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (a, b, c) = (HostId::new("a"), HostId::new("b"), HostId::new("c"));
        let s1 = SessionId::new("s1");
        let created = serde_json::json!({
            "type": "session_created", "repo": "/repo", "worktree": "/wt", "branch": "b",
            "provider": "claude", "account_id": "main", "model": "m",
            "permission_mode": "ask"
        });
        let journal = |records: Vec<JournalRecord>| Batch {
            session_id: s1.clone(),
            events: records,
        };
        assert!(store.claim(&a, &s1).unwrap().is_empty());
        store
            .put_summary(&a, &summary("s1", None, SessionStatus::Running))
            .unwrap();
        store
            .append(&a, &journal(vec![event(1, created.clone())]))
            .unwrap();
        assert_eq!(store.host_of(&s1).unwrap(), Some(a.clone()));

        // B recovers it: A's copy is superseded once, and the fleet shows B's.
        assert_eq!(store.claim(&b, &s1).unwrap(), std::slice::from_ref(&a));
        assert!(store.claim(&b, &s1).unwrap().is_empty());
        store
            .put_summary(&b, &summary("s1", None, SessionStatus::Idle))
            .unwrap();
        store
            .append(&b, &journal(vec![event(1, created.clone())]))
            .unwrap();
        assert_eq!(store.recovered_to(&a, &s1).unwrap(), Some(b.clone()));
        assert_eq!(store.recovered_to(&b, &s1).unwrap(), None);
        assert_eq!(store.host_of(&s1).unwrap(), Some(b.clone()));
        let fleet = store.fleet().unwrap();
        assert_eq!(fleet.len(), 1);
        assert_eq!(fleet[0].host_id, Some(b.clone()));
        assert_eq!(fleet[0].status, SessionStatus::Idle);

        // A comes back and replicates what it had: kept, but the session stays B's.
        assert!(store.claim(&a, &s1).unwrap().is_empty());
        store.append(&a, &journal(vec![record(2, "late")])).unwrap();
        assert_eq!(store.records(&a, &s1, 0, 10).unwrap().len(), 2);
        assert_eq!(store.host_of(&s1).unwrap(), Some(b.clone()));

        // C recovers it from B.
        assert_eq!(store.claim(&c, &s1).unwrap(), std::slice::from_ref(&b));
        assert_eq!(store.recovered_to(&a, &s1).unwrap(), Some(b));
        store
            .put_summary(&c, &summary("s1", None, SessionStatus::Idle))
            .unwrap();
        store.append(&c, &journal(vec![event(1, created)])).unwrap();
        assert_eq!(store.host_of(&s1).unwrap(), Some(c));
        assert_eq!(store.fleet().unwrap().len(), 1);
    }

    #[test]
    fn the_status_counts_what_each_host_replicated() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (a, b, idle) = (HostId::new("a"), HostId::new("b"), HostId::new("idle"));
        let paired = [
            DeviceId::new("da"),
            DeviceId::new("db"),
            DeviceId::new("di"),
        ];
        for (device, host) in paired.iter().zip([&a, &b, &idle]) {
            assert!(
                store
                    .bind(device, host, host.as_str(), None, &paired)
                    .unwrap()
            );
        }
        let at = |at: &str| -> Timestamp { at.parse().unwrap() };
        let timed = |seq, when: &str| JournalRecord {
            at: at(when),
            ..record(seq, "x")
        };
        let journal = |id: &str, records| Batch {
            session_id: SessionId::new(id),
            events: records,
        };
        // A's newest event is the last of s1, though s2 is stored after it.
        let s1 = vec![
            timed(1, "2027-01-15T08:00:00Z"),
            timed(2, "2027-01-15T09:00:00.5Z"),
        ];
        store.append(&a, &journal("s1", s1)).unwrap();
        let s2 = vec![timed(1, "2027-01-15T08:30:00Z")];
        store.append(&a, &journal("s2", s2)).unwrap();
        for id in ["s1", "s2"] {
            store
                .put_summary(&a, &summary(id, None, SessionStatus::Idle))
                .unwrap();
        }
        // B recovers s2: it counts for B, while A's copy stays held.
        store.claim(&b, &SessionId::new("s2")).unwrap();
        store
            .put_summary(&b, &summary("s2", None, SessionStatus::Idle))
            .unwrap();
        let s2 = vec![
            timed(1, "2027-01-15T08:30:00Z"),
            timed(2, "2027-01-15T10:00:00Z"),
        ];
        store.append(&b, &journal("s2", s2)).unwrap();

        let status = store.status().unwrap();
        let replication = |host: &HostId, sessions, events, last: Option<&str>| HostReplication {
            host_id: host.clone(),
            sessions,
            events,
            last_event_at: last.map(at),
            lag_ms: None,
        };
        assert_eq!(
            status.hosts,
            [
                replication(&a, 1, 3, Some("2027-01-15T09:00:00.5Z")),
                replication(&b, 1, 2, Some("2027-01-15T10:00:00Z")),
                replication(&idle, 0, 0, None),
            ]
        );
        assert_eq!((status.sessions, status.events), (2, 5));
        assert!(status.storage_bytes > 0);
    }

    /// How SQLite reads what `sql` names: one step per table or index.
    fn plan(store: &HubStore, sql: &str) -> Vec<String> {
        let mut stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let mut rows = stmt.raw_query();
        let mut steps = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            steps.push(row.get::<_, String>(3).unwrap());
        }
        steps
    }

    /// What runs for every message a host sends and every status looks journals and images
    /// up by key, and reads no image's bytes: scanning them made the hub spin a core once
    /// it held a few hundred MB, too busy to answer its hosts' pings.
    #[test]
    fn what_runs_per_message_scans_no_journal_and_reads_no_image() {
        let dir = tempfile::tempdir().unwrap();
        let store = HubStore::open(dir.path().join("hub.db")).unwrap();
        for sql in [HOSTS, OTHER_COPIES, NEWEST_EVENTS, HELD_IMAGES] {
            let steps = plan(&store, sql);
            for step in &steps {
                let scanned = step
                    .strip_prefix("SCAN ")
                    .map(|rest| rest.split(' ').next().unwrap_or_default());
                assert!(
                    !matches!(scanned, Some("events" | "e" | "m" | "attachments" | "a")),
                    "{step} in {steps:?} for {sql}"
                );
                assert!(
                    !step.contains("attachments") || step.contains("COVERING INDEX"),
                    "{step} in {steps:?} for {sql}"
                );
            }
        }
    }

    /// The steps SQLite takes to run `sql` with `params` to its last row.
    fn steps(store: &HubStore, sql: &str, params: &[&str]) -> i32 {
        let mut stmt = store.conn.prepare(sql).unwrap();
        let mut rows = stmt.query(rusqlite::params_from_iter(params)).unwrap();
        while rows.next().unwrap().is_some() {}
        drop(rows);
        stmt.get_status(rusqlite::StatementStatus::VmStep)
    }

    /// What runs for every message a host sends and every status takes as many steps however
    /// long the sessions' journals are: walking a journal for each session made the hub
    /// read every event it held for every message, and spin a core once it held a few
    /// hundred MB.
    #[test]
    fn what_runs_per_message_takes_the_same_steps_however_long_the_journals() {
        let steps_with = |events: usize| {
            let dir = tempfile::tempdir().unwrap();
            let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
            let (host, device) = (HostId::new("h1"), DeviceId::new("d1"));
            assert!(
                store
                    .bind(&device, &host, "box", CAP, std::slice::from_ref(&device))
                    .unwrap()
            );
            let mut records = vec![event(1, created())];
            records.extend((2..=events as Seq).map(|seq| record(seq, "x")));
            for chunk in records.chunks(MAX_BATCH_EVENTS) {
                let batch = Batch {
                    session_id: SessionId::new("s1"),
                    events: chunk.to_vec(),
                };
                store.append(&host, &batch).unwrap();
            }
            store
                .put_summary(&host, &summary("s1", None, SessionStatus::Running))
                .unwrap();
            [
                (FLEET, &[][..]),
                (HOSTS, &[]),
                (NEWEST_EVENTS, &[]),
                (OTHER_COPIES, &["h2", "s1"]),
                (HELD_IMAGES, &["h1"]),
            ]
            .map(|(sql, params)| (sql, steps(&store, sql, params)))
        };
        let (short, long) = (steps_with(2), steps_with(2000));
        for ((sql, short), (_, long)) in short.into_iter().zip(long) {
            assert!(
                long <= short + 20,
                "{short} steps with 2 events, {long} with 2000: {sql}"
            );
        }
    }

    #[test]
    fn a_host_replicates_from_one_paired_device() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (h1, h2) = (HostId::new("h1"), HostId::new("h2"));
        let (d1, d2) = (DeviceId::new("d1"), DeviceId::new("d2"));
        let paired = [d1.clone(), d2.clone()];
        assert!(store.bind(&d1, &h1, "box", None, &paired).unwrap());
        assert!(store.bind(&d1, &h1, "box-renamed", None, &paired).unwrap());
        // d1 is h1; it cannot claim another host, nor d2 claim h1 while d1 is paired.
        assert!(!store.bind(&d1, &h2, "other", None, &paired).unwrap());
        assert!(!store.bind(&d2, &h1, "box", None, &paired).unwrap());
        // Once d1 is revoked, a new device may take over h1.
        assert!(
            store
                .bind(&d2, &h1, "box", None, std::slice::from_ref(&d2))
                .unwrap()
        );
        let seen: Timestamp = "2027-01-15T09:00:00Z".parse().unwrap();
        store.seen(&d2, seen).unwrap();
        assert_eq!(store.devices_of(&h1).unwrap(), [d1.clone(), d2.clone()]);
        assert!(store.devices_of(&h2).unwrap().is_empty());
        assert_eq!(store.host_devices().unwrap(), [d1, d2]);
        let hosts = store.hosts().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(
            (hosts[0].host_name.as_str(), hosts[0].seen_at),
            ("box", seen)
        );
    }

    fn png(session: &str, id: &str, len: usize) -> AttachmentData {
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.resize(len, b'x');
        AttachmentData {
            session_id: SessionId::new(session),
            attachment: herder_protocol::Attachment {
                attachment_id: AttachmentId::new(id),
                media_type: "image/png".into(),
                size: len as u64,
                name: None,
            },
            data: Bytes(data),
        }
    }

    fn held(store: &HubStore, host: &HostId, session: &str, id: &str) -> bool {
        store
            .attachment(host, &SessionId::new(session), &AttachmentId::new(id))
            .unwrap()
            .is_some()
    }

    #[test]
    fn images_are_kept_only_within_the_hosts_cap_oldest_evicted_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (host, device) = (HostId::new("h1"), DeviceId::new("d1"));
        let paired = std::slice::from_ref(&device);

        // Off: nothing is kept, and nothing fails.
        assert!(store.bind(&device, &host, "box", None, paired).unwrap());
        assert_eq!(
            store
                .put_attachment(&host, &png("s1", "a", 100), None)
                .unwrap(),
            Kept::Off
        );
        assert!(!held(&store, &host, "s1", "a"));

        assert!(
            store
                .bind(&device, &host, "box", Some(250), paired)
                .unwrap()
        );
        let cap = Some(250);
        for id in ["a", "b"] {
            assert_eq!(
                store
                    .put_attachment(&host, &png("s1", id, 100), cap)
                    .unwrap(),
                Kept::Stored { evicted: 0 }
            );
        }
        // Another host's images never make room for this one's.
        let other = HostId::new("h2");
        store
            .put_attachment(&other, &png("s9", "z", 200), cap)
            .unwrap();
        assert_eq!(
            store
                .put_attachment(&host, &png("s2", "c", 100), cap)
                .unwrap(),
            Kept::Stored { evicted: 1 }
        );
        assert!(!held(&store, &host, "s1", "a"));
        assert!(held(&store, &host, "s1", "b") && held(&store, &host, "s2", "c"));
        assert!(held(&store, &other, "s9", "z"));
        // Bigger than the cap alone: refused, and nothing evicted for it.
        assert_eq!(
            store
                .put_attachment(&host, &png("s2", "d", 300), cap)
                .unwrap(),
            Kept::OverCap
        );
        assert!(held(&store, &host, "s1", "b"));

        let usage = |store: &HubStore| {
            let hosts = store.hosts().unwrap();
            let record = hosts.iter().find(|h| h.host_id == host).unwrap();
            (record.attachments_cap, record.attachment_bytes)
        };
        assert_eq!(usage(&store), (Some(250), 200));
        // A lower cap in the next hello evicts at once.
        assert!(
            store
                .bind(&device, &host, "box", Some(150), paired)
                .unwrap()
        );
        assert_eq!(usage(&store), (Some(150), 100));
        assert!(!held(&store, &host, "s1", "b") && held(&store, &host, "s2", "c"));
        // Turned off, what is held stays.
        assert!(store.bind(&device, &host, "box", None, paired).unwrap());
        assert_eq!(usage(&store), (None, 100));
    }

    fn created() -> serde_json::Value {
        serde_json::json!({
            "type": "session_created", "repo": "/repo", "worktree": "/wt", "branch": "b",
            "provider": "claude", "account_id": "main", "model": "m",
            "permission_mode": "ask"
        })
    }

    /// Replicates session `id` of `host` with `events` events, last changed `days` ago.
    fn replicate(store: &mut HubStore, host: &HostId, id: &str, status: SessionStatus, days: i64) {
        let mut events = vec![event(1, created())];
        events.push(record(2, "x"));
        store
            .append(
                host,
                &Batch {
                    session_id: SessionId::new(id),
                    events,
                },
            )
            .unwrap();
        let updated_at = Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
        store
            .put_summary(
                host,
                &SessionSummary {
                    updated_at,
                    head_seq: 2,
                    ..summary(id, None, status)
                },
            )
            .unwrap();
        store
            .put_attachment(host, &png(id, "img", 10), CAP)
            .unwrap();
    }

    #[test]
    fn archived_sessions_of_online_hosts_are_pruned_and_not_taken_back_while_archived() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (live, dead) = (HostId::new("live"), HostId::new("dead"));
        replicate(&mut store, &live, "old", SessionStatus::Archived, 91);
        replicate(&mut store, &live, "recent", SessionStatus::Archived, 89);
        replicate(&mut store, &live, "idle", SessionStatus::Idle, 400);
        replicate(&mut store, &dead, "ancient", SessionStatus::Archived, 400);

        let before = Timestamp::now() - jiff::SignedDuration::from_hours(24 * 90);
        let dropped = store.prune(std::slice::from_ref(&live), before).unwrap();
        assert_eq!(dropped, [(live.clone(), SessionId::new("old"))]);
        let listed: Vec<String> = store
            .fleet()
            .unwrap()
            .iter()
            .map(|head| head.session_id.to_string())
            .collect();
        assert_eq!(listed, ["ancient", "idle", "recent"]);
        assert!(!held(&store, &live, "old", "img"));
        assert!(held(&store, &dead, "ancient", "img"));
        assert!(
            store
                .prune(std::slice::from_ref(&live), before)
                .unwrap()
                .is_empty()
        );

        // The host still has it: its cursor says it is held, so the host does not send it
        // again, and what an archived session still gets is acknowledged, not kept.
        let old = SessionId::new("old");
        let cursors = store.cursors(&live).unwrap();
        assert!(cursors.contains(&Cursor {
            session_id: old.clone(),
            after_seq: 2
        }));
        let archived = SessionSummary {
            head_seq: 3,
            ..summary("old", None, SessionStatus::Archived)
        };
        store.put_summary(&live, &archived).unwrap();
        let late = Batch {
            session_id: old.clone(),
            events: vec![record(3, "pr merged")],
        };
        assert_eq!(store.append(&live, &late).unwrap(), Outcome::Acked(3));
        assert!(store.records(&live, &old, 0, 10).unwrap().is_empty());
        assert_eq!(store.fleet().unwrap().len(), 3);

        // Unarchived, it is taken back: its next batch finds nothing held, and the host sends
        // it from the start.
        store
            .put_summary(&live, &summary("old", None, SessionStatus::Idle))
            .unwrap();
        let next = Batch {
            session_id: old.clone(),
            events: vec![record(4, "again")],
        };
        assert_eq!(
            store.append(&live, &next).unwrap(),
            Outcome::Rejected {
                held: 0,
                reason: RejectReason::Gap
            }
        );
        let whole = Batch {
            session_id: old.clone(),
            events: vec![event(1, created()), record(2, "x")],
        };
        assert_eq!(store.append(&live, &whole).unwrap(), Outcome::Acked(2));
        assert_eq!(store.fleet().unwrap().len(), 4);
    }

    #[test]
    fn forgetting_a_host_drops_everything_it_replicated() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = HubStore::open(dir.path().join("hub.db")).unwrap();
        let (gone, kept) = (HostId::new("gone"), HostId::new("kept"));
        let (d1, d2) = (DeviceId::new("d1"), DeviceId::new("d2"));
        assert!(
            store
                .bind(&d1, &gone, "old-box", CAP, std::slice::from_ref(&d1))
                .unwrap()
        );
        assert!(
            store
                .bind(&d2, &kept, "box", CAP, std::slice::from_ref(&d2))
                .unwrap()
        );
        replicate(&mut store, &gone, "s1", SessionStatus::Idle, 1);
        replicate(&mut store, &gone, "s2", SessionStatus::Archived, 1);
        replicate(&mut store, &kept, "s3", SessionStatus::Idle, 1);
        // `gone` recovered s3 from `kept` once; forgetting it shows `kept`'s copy again.
        store.claim(&gone, &SessionId::new("s3")).unwrap();
        assert_eq!(store.fleet().unwrap().len(), 2);

        assert_eq!(store.forget(&gone).unwrap(), 2);
        assert!(store.devices_of(&gone).unwrap().is_empty());
        let hosts = store.hosts().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(
            (hosts[0].sessions, hosts[0].attachment_bytes),
            (1, 10),
            "{hosts:?}"
        );
        assert!(store.cursors(&gone).unwrap().is_empty());
        assert!(!held(&store, &gone, "s1", "img"));
        let fleet = store.fleet().unwrap();
        assert_eq!(fleet.len(), 1);
        assert_eq!(fleet[0].host_id, Some(kept));
    }

    #[test]
    fn secrets_are_kept_encrypted_and_a_forgotten_host_loses_its_grants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let mut store = HubStore::open(&path).unwrap();
        let (granted, other) = (HostId::new("granted"), HostId::new("other"));
        store
            .conn
            .execute_batch(
                "INSERT INTO secret_sets VALUES ('prod', '2027-01-15T08:00:00Z');
                 INSERT INTO secrets VALUES ('prod', 'STRIPE_KEY', 'Stripe', x'00', x'01',
                     '2027-01-15T08:00:00Z');
                 INSERT INTO secret_grants VALUES ('prod', 'granted', 0), ('prod', 'other', 0),
                     ('prod', 'granted', 1);
                 INSERT INTO secret_audit (at, host_id, session_id, set_name, name)
                     VALUES ('2027-01-15T08:00:00Z', 'granted', 's1', 'prod', 'STRIPE_KEY');",
            )
            .unwrap();
        // The columns hold ciphertext and nonce; no column could hold a plaintext value.
        let columns: Vec<String> = store
            .conn
            .prepare("SELECT name FROM pragma_table_info('secrets')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            columns,
            [
                "set_name",
                "name",
                "description",
                "nonce",
                "ciphertext",
                "updated_at"
            ]
        );
        // A set is granted to a host at most once each way.
        assert!(
            store
                .conn
                .execute(
                    "INSERT INTO secret_grants VALUES ('prod', 'granted', 0)",
                    []
                )
                .is_err()
        );
        // A fetch is for a session or a purpose, never both nor neither.
        for (session, purpose) in [("NULL", "NULL"), ("'s1'", "'bot:team'")] {
            let audit = format!(
                "INSERT INTO secret_audit (at, host_id, session_id, purpose, set_name, name)
                 VALUES ('2027-01-15T08:00:00Z', 'granted', {session}, {purpose}, 'prod', 'K')"
            );
            assert!(
                store.conn.execute(&audit, []).is_err(),
                "{session}, {purpose}"
            );
        }

        store.forget(&granted).unwrap();
        let grants: Vec<String> = store
            .conn
            .prepare("SELECT host_id FROM secret_grants")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(grants, [other.as_str()]);
        // The audit outlives the host it records.
        let audited: u32 = store
            .conn
            .query_row("SELECT COUNT(*) FROM secret_audit", [], |row| row.get(0))
            .unwrap();
        assert_eq!(audited, 1);

        // Reopening migrates nothing twice.
        drop(store);
        HubStore::open(&path).unwrap();
    }

    #[test]
    fn no_host_resolves_the_hubs_tracker_sign_ins_even_if_granted() {
        let dir = tempfile::tempdir().unwrap();
        let store = HubStore::open(dir.path().join("hub.db")).unwrap();
        // A grant from before the set was the hub's own.
        store
            .conn
            .execute_batch(
                "INSERT INTO hosts (host_id, device_id, host_name, seen_at)
                     VALUES ('devbox', 'device', 'devbox', '2027-01-15T08:00:00Z');
                 INSERT INTO secret_sets VALUES ('trackers', '2027-01-15T08:00:00Z');
                 INSERT INTO secrets VALUES ('trackers', 'JIRA_PROJECT_TOKENS', '', x'00',
                     x'01', '2027-01-15T08:00:00Z');
                 INSERT INTO secret_grants VALUES ('trackers', 'devbox', 0),
                     ('trackers', 'devbox', 1);",
            )
            .unwrap();
        for host_use in [false, true] {
            for name in ["JIRA_PROJECT_TOKENS", "trackers/JIRA_PROJECT_TOKENS"] {
                let resolved = store
                    .resolve_secrets(&HostId::new("devbox"), host_use, &[name.parse().unwrap()])
                    .unwrap();
                assert!(resolved.is_err(), "{name} resolved");
            }
        }
    }

    #[test]
    fn grants_and_fetches_from_before_host_use_are_for_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hub.db");
        let conn = Connection::open(&path).unwrap();
        let before = MIGRATIONS
            .iter()
            .position(|sql| sql.contains("secret_grants_new"))
            .unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as u32)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO hosts (host_id, device_id, host_name, seen_at)
                 VALUES ('granted', 'device', 'devbox', '2027-01-15T08:00:00Z');
             INSERT INTO secret_sets VALUES ('prod', '2027-01-15T08:00:00Z');
             INSERT INTO secret_grants VALUES ('prod', 'granted');
             INSERT INTO secret_audit (at, host_id, session_id, set_name, name)
                 VALUES ('2027-01-15T08:00:00Z', 'granted', 's1', 'prod', 'STRIPE_KEY');",
        )
        .unwrap();
        drop(conn);

        let mut store = HubStore::open(&path).unwrap();
        let sets = store.secret_sets().unwrap();
        assert_eq!(sets[0].hosts, [HostId::new("granted")]);
        assert!(sets[0].host_use.is_empty());
        let audit = store.secret_audit(None).unwrap();
        assert_eq!(audit[0].session_id, Some(SessionId::new("s1")));
        assert_eq!(audit[0].purpose, None);

        // Granted for host use too, each grant is revoked on its own.
        let host = HostId::new("granted");
        assert_eq!(
            store.grant_secret_set("prod", &host, true).unwrap(),
            Grant::Granted
        );
        assert!(store.revoke_secret_set("prod", &host, false).unwrap());
        assert!(!store.revoke_secret_set("prod", &host, false).unwrap());
        let sets = store.secret_sets().unwrap();
        assert!(sets[0].hosts.is_empty());
        assert_eq!(sets[0].host_use, [host]);
    }
}
