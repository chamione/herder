//! Projections: the read models each appended event updates, inside the append's transaction.

use herder_protocol::{Event, EventBody, HostId, PullRequest, SessionId, SessionStatus};
use rusqlite::{Transaction, params};

use crate::{Result, SqlTime, tag};

/// Applies `event` to the `sessions`, `session_prs`, `session_branches` and `session_threads`
/// read models.
pub(crate) fn apply(tx: &Transaction<'_>, event: &Event) -> Result<()> {
    let id = event.session_id.as_str();
    match &event.body {
        EventBody::SessionCreated {
            repo,
            worktree,
            branch,
            provider,
            account_id,
            model,
            permission_mode,
            parent,
            parent_host,
            task,
            chat,
            origin,
            personal_agent,
            schedule_run,
            ..
        } => {
            let origin = origin.as_ref().map(serde_json::to_string).transpose()?;
            let schedule_run = schedule_run
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            tx.prepare_cached(
                "INSERT INTO sessions (session_id, repo, worktree, branch, provider, account_id,
                     model, permission_mode, parent, parent_host, task, status, last_seq, updated_at,
                     chat, origin, personal_agent, schedule_run)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18)",
            )?
            .execute(params![
                id,
                repo,
                worktree,
                branch,
                provider.as_str(),
                account_id.as_str(),
                model,
                tag(permission_mode)?,
                parent.as_ref().map(SessionId::as_str),
                parent_host.as_ref().map(HostId::as_str),
                task,
                tag(&SessionStatus::Idle)?,
                event.seq,
                SqlTime(event.at),
                chat,
                origin,
                personal_agent.as_ref().map(herder_protocol::PersonId::as_str),
                schedule_run,
            ])?;
            if let Some(branch) = branch {
                add_branch(tx, id, branch, event.seq)?;
            }
        }
        EventBody::BranchCheckedOut { branch } => add_branch(tx, id, branch, event.seq)?,
        EventBody::SessionPromoted { .. } => {
            tx.prepare_cached(
                "UPDATE sessions SET parent = NULL, parent_host = NULL WHERE session_id = ?1",
            )?
            .execute(params![id])?;
        }
        EventBody::SessionStatusChanged { status, .. } => {
            tx.prepare_cached("UPDATE sessions SET status = ?2 WHERE session_id = ?1")?
                .execute(params![id, tag(status)?])?;
        }
        EventBody::ModelSwitched { model } => {
            tx.prepare_cached("UPDATE sessions SET model = ?2 WHERE session_id = ?1")?
                .execute(params![id, model])?;
        }
        EventBody::AccountSwitched { account_id } => {
            tx.prepare_cached("UPDATE sessions SET account_id = ?2 WHERE session_id = ?1")?
                .execute(params![id, account_id.as_str()])?;
        }
        EventBody::ProviderSwitched {
            provider,
            account_id,
            model,
        } => {
            tx.prepare_cached(
                "UPDATE sessions SET provider = ?2, account_id = ?3, model = ?4
                 WHERE session_id = ?1",
            )?
            .execute(params![id, provider.as_str(), account_id.as_str(), model])?;
        }
        EventBody::PermissionModeChanged { mode } => {
            tx.prepare_cached("UPDATE sessions SET permission_mode = ?2 WHERE session_id = ?1")?
                .execute(params![id, tag(mode)?])?;
        }
        EventBody::TitleChanged { title, source } => {
            tx.prepare_cached(
                "UPDATE sessions SET title = ?2, title_source = ?3 WHERE session_id = ?1",
            )?
            .execute(params![id, title, tag(source)?])?;
        }
        EventBody::SummaryChanged { summary } => {
            tx.prepare_cached("UPDATE sessions SET summary = ?2 WHERE session_id = ?1")?
                .execute(params![id, summary])?;
        }
        EventBody::PrLinked { pr } => {
            write_pr(
                tx,
                "INSERT INTO session_prs (session_id, number, url, title, state, ci, review,
                     mergeable, head_branch, head_sha, unresolved_threads)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (session_id, number) DO UPDATE SET url = excluded.url,
                     title = excluded.title, state = excluded.state, ci = excluded.ci,
                     review = excluded.review, mergeable = excluded.mergeable,
                     head_branch = excluded.head_branch, head_sha = excluded.head_sha,
                     unresolved_threads = excluded.unresolved_threads",
                id,
                pr,
            )?;
        }
        // An update for a pull request that is not tracked (e.g. it arrives after an unlink) is
        // journaled but does not bring the pull request back.
        EventBody::PrUpdated { pr } => {
            write_pr(
                tx,
                "UPDATE session_prs SET url = ?3, title = ?4, state = ?5, ci = ?6, review = ?7,
                     mergeable = ?8, head_branch = ?9, head_sha = ?10, unresolved_threads = ?11
                 WHERE session_id = ?1 AND number = ?2",
                id,
                pr,
            )?;
        }
        EventBody::ThreadLinked { thread } => {
            tx.prepare_cached(
                "INSERT INTO session_threads (session_id, kind, bot_id, channel_id, thread_id,
                     url, first_seen_seq)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (session_id, bot_id, channel_id, thread_id)
                     DO UPDATE SET url = excluded.url",
            )?
            .execute(params![
                id,
                tag(&thread.kind)?,
                thread.bot_id.as_str(),
                thread.channel_id,
                thread.thread_id,
                thread.url,
                event.seq,
            ])?;
        }
        EventBody::PrUnlinked { number } => {
            tx.prepare_cached("DELETE FROM session_prs WHERE session_id = ?1 AND number = ?2")?
                .execute(params![id, number])?;
        }
        EventBody::TurnStarted { .. }
        | EventBody::TurnCompleted { .. }
        | EventBody::TurnInterrupted { .. }
        | EventBody::TurnFailed { .. }
        | EventBody::ItemAdded { .. }
        | EventBody::ApprovalRequested { .. }
        | EventBody::ApprovalEscalated { .. }
        | EventBody::ApprovalResolved { .. }
        | EventBody::QuestionAsked { .. }
        | EventBody::QuestionEscalated { .. }
        | EventBody::QuestionAnswered { .. }
        | EventBody::ChildSpawned { .. }
        | EventBody::ChildReported { .. }
        | EventBody::SessionForked { .. }
        | EventBody::ArtifactPublished { .. }
        | EventBody::Unknown => {}
    }
    tx.prepare_cached("UPDATE sessions SET last_seq = ?2, updated_at = ?3 WHERE session_id = ?1")?
        .execute(params![id, event.seq, SqlTime(event.at)])?;
    Ok(())
}

/// Records that the session owns `branch`; a branch it already owns keeps its first seq.
fn add_branch(tx: &Transaction<'_>, session_id: &str, branch: &str, seq: u64) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO session_branches (session_id, branch, first_seen_seq) VALUES (?1, ?2, ?3)
         ON CONFLICT (session_id, branch) DO NOTHING",
    )?
    .execute(params![session_id, branch, seq])?;
    Ok(())
}

fn write_pr(tx: &Transaction<'_>, sql: &str, session_id: &str, pr: &PullRequest) -> Result<()> {
    tx.prepare_cached(sql)?.execute(params![
        session_id,
        pr.number,
        pr.url,
        pr.title,
        tag(&pr.state)?,
        tag(&pr.ci)?,
        tag(&pr.review)?,
        tag(&pr.mergeable)?,
        pr.head_branch,
        pr.head_sha,
        pr.unresolved_threads,
    ])?;
    Ok(())
}
