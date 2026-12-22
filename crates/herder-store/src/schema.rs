//! The database schema and its ordered migrations, tracked in SQLite's `user_version`.

use rusqlite::{Connection, TransactionBehavior};

use crate::{Error, Result};

/// Migration `i` takes the schema from version `i` to `i + 1`. Append only; never edit a shipped entry.
const MIGRATIONS: &[&str] = &[
    V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17, V18, V19, V20, V21,
    V22, V23, V24,
];

/// Schema version this build writes.
pub(crate) const VERSION: u32 = MIGRATIONS.len() as u32;

const V1: &str = "
CREATE TABLE events (
    session_id TEXT    NOT NULL,
    seq        INTEGER NOT NULL,
    at         TEXT    NOT NULL,
    by         TEXT,
    event_type TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    PRIMARY KEY (session_id, seq)
) STRICT;

CREATE TABLE sessions (
    session_id      TEXT    NOT NULL PRIMARY KEY,
    repo            TEXT    NOT NULL,
    worktree        TEXT    NOT NULL,
    branch          TEXT    NOT NULL,
    provider        TEXT    NOT NULL,
    account_id      TEXT    NOT NULL,
    model           TEXT    NOT NULL,
    permission_mode TEXT    NOT NULL,
    status          TEXT    NOT NULL,
    last_seq        INTEGER NOT NULL,
    updated_at      TEXT    NOT NULL
) STRICT;

CREATE TABLE session_prs (
    session_id TEXT    NOT NULL,
    number     INTEGER NOT NULL,
    url        TEXT    NOT NULL,
    title      TEXT    NOT NULL,
    state      TEXT    NOT NULL,
    ci         TEXT    NOT NULL,
    review     TEXT    NOT NULL,
    mergeable  TEXT    NOT NULL,
    PRIMARY KEY (session_id, number)
) STRICT;
";

/// Task trees: a child session's primary session and its task label.
const V2: &str = "
ALTER TABLE sessions ADD COLUMN parent TEXT;
ALTER TABLE sessions ADD COLUMN task TEXT;
CREATE INDEX sessions_parent ON sessions (parent);
";

/// Every branch a session has owned, with the seq of the event that first named it: the
/// branch of `session_created`, then each `branch_checked_out`. Backfilled from `sessions`,
/// whose rows are always created at seq 1.
const V3: &str = "
CREATE TABLE session_branches (
    session_id     TEXT    NOT NULL,
    branch         TEXT    NOT NULL,
    first_seen_seq INTEGER NOT NULL,
    PRIMARY KEY (session_id, branch)
) STRICT;
INSERT INTO session_branches (session_id, branch, first_seen_seq)
    SELECT session_id, branch, 1 FROM sessions;
";

/// Daemon state that must outlive a restart but is not part of any journal: the result of
/// each accepted command, by user and command id, so a resend is not applied twice; and each
/// session's prompts still waiting for their turn, in order. Neither is a projection.
const V4: &str = "
CREATE TABLE command_results (
    n          INTEGER NOT NULL PRIMARY KEY,
    user_id    TEXT    NOT NULL,
    command_id TEXT    NOT NULL,
    result     TEXT    NOT NULL,
    UNIQUE (user_id, command_id)
) STRICT;

CREATE TABLE queued_prompts (
    session_id TEXT    NOT NULL,
    position   INTEGER NOT NULL,
    by         TEXT,
    text       TEXT    NOT NULL,
    retry      INTEGER NOT NULL,
    PRIMARY KEY (session_id, position)
) STRICT;
";

/// The branch a tracked pull request merges from; unknown for those tracked before.
const V5: &str = "
ALTER TABLE session_prs ADD COLUMN head_branch TEXT;
";

/// Daemon state, not a projection: the vendor CLI's own id for each session's latest CLI
/// session, with the provider and account it ran on, so a later start can resume it natively.
const V6: &str = "
CREATE TABLE native_sessions (
    session_id TEXT NOT NULL PRIMARY KEY,
    provider   TEXT NOT NULL,
    account_id TEXT NOT NULL,
    native_id  TEXT NOT NULL
) STRICT;
";

/// The images each queued prompt carries, as a JSON array of attachments; none for those
/// queued before.
const V7: &str = "
ALTER TABLE queued_prompts ADD COLUMN attachments TEXT NOT NULL DEFAULT '[]';
";

/// Session titles: the latest `title_changed` and who chose it; untitled for sessions before.
const V8: &str = "
ALTER TABLE sessions ADD COLUMN title TEXT;
ALTER TABLE sessions ADD COLUMN title_source TEXT;
";

/// A queued retry waits until the account's reported usage reset, across daemon restarts.
const V9: &str = "ALTER TABLE queued_prompts ADD COLUMN retry_at TEXT;";

/// Persist authenticated agent provenance while a prompt waits for its turn.
const V10: &str = "
ALTER TABLE queued_prompts ADD COLUMN agent_message TEXT;
CREATE TABLE agent_message_receipts (
    recipient TEXT NOT NULL,
    sender TEXT NOT NULL,
    message_id TEXT NOT NULL,
    text TEXT NOT NULL,
    PRIMARY KEY (recipient, sender, message_id)
) STRICT;
";

/// Each queued prompt's id, by which clients edit the queue; prompts queued before get one now.
const V11: &str = "
ALTER TABLE queued_prompts ADD COLUMN prompt_id TEXT NOT NULL DEFAULT '';
UPDATE queued_prompts SET prompt_id = lower(hex(randomblob(16)));
";

/// Remote parents: the host of a child's primary session when it runs on another machine.
const V12: &str = "ALTER TABLE sessions ADD COLUMN parent_host TEXT;";

/// Daemon state, not a projection: the tokens and cost of each completed turn, with the
/// account, provider and model it ran on, kept for usage summaries. `at_ms` is when the turn
/// completed, in Unix milliseconds, so periods compare as numbers.
const V13: &str = "
CREATE TABLE turn_usage (
    session_id     TEXT    NOT NULL,
    turn_id        TEXT    NOT NULL,
    account_id     TEXT    NOT NULL,
    provider       TEXT    NOT NULL,
    model          TEXT    NOT NULL,
    input          INTEGER NOT NULL,
    output         INTEGER NOT NULL,
    cache_read     INTEGER NOT NULL,
    cache_write    INTEGER NOT NULL,
    cost_usd       REAL,
    cost_estimated INTEGER NOT NULL,
    at_ms          INTEGER NOT NULL,
    PRIMARY KEY (session_id, turn_id)
) STRICT;
CREATE INDEX turn_usage_at ON turn_usage (at_ms);
";

/// Sessions without a branch: those that work in a folder that is not a git repository with a
/// commit. SQLite cannot drop a `NOT NULL`, so the table is rebuilt.
const V14: &str = "
CREATE TABLE sessions_v14 (
    session_id      TEXT    NOT NULL PRIMARY KEY,
    repo            TEXT    NOT NULL,
    worktree        TEXT    NOT NULL,
    branch          TEXT,
    provider        TEXT    NOT NULL,
    account_id      TEXT    NOT NULL,
    model           TEXT    NOT NULL,
    permission_mode TEXT    NOT NULL,
    status          TEXT    NOT NULL,
    last_seq        INTEGER NOT NULL,
    updated_at      TEXT    NOT NULL,
    parent          TEXT,
    task            TEXT,
    title           TEXT,
    title_source    TEXT,
    parent_host     TEXT
) STRICT;
INSERT INTO sessions_v14 (session_id, repo, worktree, branch, provider, account_id, model,
        permission_mode, status, last_seq, updated_at, parent, task, title, title_source,
        parent_host)
    SELECT session_id, repo, worktree, branch, provider, account_id, model, permission_mode,
        status, last_seq, updated_at, parent, task, title, title_source, parent_host
    FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_v14 RENAME TO sessions;
CREATE INDEX sessions_parent ON sessions (parent);
";

/// A tracked pull request's head commit and unresolved review threads; unknown for those
/// tracked before until they next update.
const V15: &str = "
ALTER TABLE session_prs ADD COLUMN head_sha TEXT;
ALTER TABLE session_prs ADD COLUMN unresolved_threads INTEGER;
";

/// Events by type and time, for usage summaries that count limit hits and failovers.
const V16: &str = "CREATE INDEX events_type_at ON events (event_type, at);";

/// Chats: sessions about no project. Every session before was about one.
const V17: &str = "ALTER TABLE sessions ADD COLUMN chat INTEGER NOT NULL DEFAULT 0;";

/// Chat threads linked to each session, with the seq of the event that first linked each.
/// No session before had one.
const V18: &str = "
CREATE TABLE session_threads (
    session_id     TEXT    NOT NULL,
    kind           TEXT    NOT NULL,
    bot_id         TEXT    NOT NULL,
    channel_id     TEXT    NOT NULL,
    thread_id      TEXT    NOT NULL,
    url            TEXT,
    first_seen_seq INTEGER NOT NULL,
    PRIMARY KEY (session_id, bot_id, channel_id, thread_id)
) STRICT;
";

/// The bot that started each session, as JSON; none for one the apps or an agent started.
/// A bot-started session before is recognised by its creator, "via ‹bot›, ‹name›", and the
/// thread linked to it first; its channel had no name recorded, so it gets the channel's id.
const V19: &str = "
ALTER TABLE sessions ADD COLUMN origin TEXT;
UPDATE sessions SET origin = (
    SELECT json_object(
        'bot_id', t.bot_id,
        'kind', t.kind,
        'by', substr(e.by, instr(e.by, ', ') + 2),
        'place', CASE
            WHEN (t.kind = 'slack' AND t.channel_id LIKE 'D%')
                OR (t.kind = 'telegram' AND t.channel_id NOT LIKE '-%')
            THEN json_object('type', 'direct')
            ELSE json_object('type', 'channel', 'name', t.channel_id)
        END)
    FROM events e JOIN session_threads t ON t.session_id = e.session_id
    WHERE e.session_id = sessions.session_id AND e.seq = 1
        AND e.by LIKE 'via %, %'
    ORDER BY t.first_seen_seq
    LIMIT 1
);
";

/// The facts each bot remembers, in order: `position` keeps a fact's place when it changes.
/// `thread` and `place` are the [`herder_protocol::ThreadLink`] and
/// [`herder_protocol::BotPlace`] it was learned in, as JSON.
const V20: &str = "
CREATE TABLE bot_facts (
    bot_id     TEXT    NOT NULL,
    fact_id    TEXT    NOT NULL,
    position   INTEGER NOT NULL,
    text       TEXT    NOT NULL,
    learned_at TEXT    NOT NULL,
    thread     TEXT,
    place      TEXT,
    by         TEXT,
    PRIMARY KEY (bot_id, fact_id)
) STRICT;
";

/// Published web artifacts have their own timeline, independent of session attachments.
const V21: &str = "
CREATE TABLE artifact_versions (
    ordinal         INTEGER NOT NULL PRIMARY KEY,
    artifact_id     TEXT    NOT NULL,
    version_id      TEXT    NOT NULL,
    base_version_id TEXT,
    storage_ref     TEXT    NOT NULL,
    published_at    TEXT    NOT NULL,
    retain_until    TEXT,
    UNIQUE (artifact_id, version_id),
    FOREIGN KEY (artifact_id, base_version_id)
        REFERENCES artifact_versions (artifact_id, version_id)
) STRICT;

CREATE INDEX artifact_versions_history ON artifact_versions (artifact_id, ordinal);

CREATE TABLE artifact_heads (
    artifact_id TEXT NOT NULL PRIMARY KEY,
    version_id  TEXT NOT NULL,
    FOREIGN KEY (artifact_id, version_id)
        REFERENCES artifact_versions (artifact_id, version_id)
) STRICT;
";

/// Session summaries: the latest `summary_changed`; none for sessions before.
const V22: &str = "ALTER TABLE sessions ADD COLUMN summary TEXT;";

/// Personal agents: the person a session is the personal agent of; none for sessions before.
const V23: &str = "ALTER TABLE sessions ADD COLUMN personal_agent TEXT;";

/// Scheduled runs: the job and run a session is the session of, as JSON; none for sessions
/// before.
const V24: &str = "ALTER TABLE sessions ADD COLUMN schedule_run TEXT;";

/// Brings the schema up to [`VERSION`] in one transaction, refusing a database from a newer build.
pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if found > VERSION {
        return Err(Error::TooNew {
            found,
            supported: VERSION,
        });
    }
    for sql in &MIGRATIONS[found as usize..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    Ok(())
}
