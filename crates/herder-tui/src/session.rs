//! What the TUI knows of one session, folded from its subscription's updates: the facts the
//! session list shows and the transcript the session view renders.

use std::collections::{HashMap, HashSet};

use herder_client_core::SessionUpdate;
use herder_protocol::{
    AccountId, Answer, Answerer, ApprovalId, ApprovalOutcome, AttachmentId, ErrorClass,
    EscalationReason, Event, EventBody, HostId, Item, ItemBody, ItemId, PermissionMode, Provider,
    PullRequest, QuestionId, Route, SecretRequest, SessionId, SessionStatus, Timestamp,
    TitleSource, TurnId,
};

/// A session of a machine; the key of everything per session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionKey {
    /// The machine.
    pub host_id: HostId,
    /// The session.
    pub session_id: SessionId,
}

/// One session as built from its events.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// The session.
    pub id: SessionId,
    /// Whether its first update arrived; until then only the id is known.
    pub loaded: bool,
    /// Repository path on the host.
    pub repo: String,
    /// The session's worktree on the host.
    pub worktree: String,
    /// Branch the session works on now; empty for one that works in its folder itself.
    pub branch: String,
    /// Current model, in the provider's naming.
    pub model: String,
    /// Primary session of its task; `None` for a top-level session.
    pub parent: Option<SessionId>,
    /// The machine the primary runs on when that is another machine.
    pub parent_host: Option<HostId>,
    /// Task label, for a child session.
    pub task: Option<String>,
    /// The session's title, and who chose it; `None` until it has one.
    pub title: Option<(String, TitleSource)>,
    /// Latest status.
    pub status: SessionStatus,
    /// Reported usage reset for a scheduled retry.
    pub retry_at: Option<Timestamp>,
    /// Completed transcript entries, oldest first.
    pub entries: Vec<Entry>,
    /// Items streaming now, with their text so far.
    pub streaming: Vec<Item>,
    /// Account it runs on.
    pub account_id: Option<AccountId>,
    /// Provider of that account.
    pub provider: Option<Provider>,
    /// Current permission mode.
    pub permission_mode: PermissionMode,
    /// The turn running now, from its start to its end.
    pub turn: Option<TurnId>,
    /// When the running turn started.
    pub turn_started: Option<Timestamp>,
    /// When each item joined the transcript, and each turn started: what durations are
    /// counted from.
    pub times: HashMap<ItemId, Timestamp>,
    /// Tool calls an approval was asked for, by their item, and how it stands.
    pub tool_approvals: HashMap<ItemId, ToolApproval>,
    /// Approval requests nobody answered yet, oldest first.
    pub approvals: Vec<PendingApproval>,
    /// Questions nobody answered yet, oldest first.
    pub questions: Vec<PendingQuestion>,
    /// Prompts this TUI sent that the transcript does not hold yet, oldest first: each shows
    /// at its end from the moment it is sent until the daemon's item for it arrives.
    pub outbox: Vec<Outgoing>,
    /// Pull requests linked to the session now, in the order they were linked.
    pub prs: Vec<PullRequest>,
    /// Images its prompts carried that its machine does not have, as fetching them told:
    /// the hub never got them, so a session recovered from it lacks them.
    pub not_backed_up: HashSet<AttachmentId>,
    /// Seq of the latest event folded in; 0 before any.
    pub seq: u64,
}

/// A prompt sent from this TUI, shown until the daemon journals it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    /// What was sent.
    pub text: String,
    /// Where it is.
    pub state: Delivery,
}

/// Where a sent prompt is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// On its way to the daemon.
    Sending,
    /// The daemon has it: it starts once the session is free and its CLI is up.
    Delivered,
    /// The daemon refused it, or it never got there; why.
    Failed(String),
}

/// An approval request waiting for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    /// The request.
    pub id: ApprovalId,
    /// The tool call it asks about.
    pub tool_call_id: ItemId,
    /// What the agent wants to do.
    pub summary: String,
    /// Who is asked first; a user can always answer.
    pub routed_to: Route,
    /// Why it went to the user rather than the primary session, for a child's request.
    pub reason: Option<EscalationReason>,
    /// What the primary session told the user when it escalated the request.
    pub note: Option<String>,
    /// When it was put to whoever it waits on now: asked, or escalated.
    pub since: Timestamp,
    /// For an agent's `request_secret`, the secret it asks the user to supply.
    pub secret_request: Option<SecretRequest>,
}

/// A question waiting for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingQuestion {
    /// The question.
    pub id: QuestionId,
    /// Turn it blocks; the question is cleared when that turn ends.
    pub turn_id: TurnId,
    /// The question, as Markdown.
    pub text: String,
    /// Answers to pick from; empty for free text.
    pub choices: Vec<String>,
    /// Whether several choices may be picked.
    pub multi_select: bool,
    /// The choices picked so far, for a multi-select question, in `choices` order.
    pub picked: Vec<u32>,
    /// Who is asked first; a user can always answer.
    pub routed_to: Route,
    /// Why it went to the user rather than the primary session, for a child's question.
    pub reason: Option<EscalationReason>,
    /// What the primary session told the user when it escalated the question.
    pub note: Option<String>,
    /// When it was put to whoever it waits on now: asked, or escalated.
    pub since: Timestamp,
}

impl PendingQuestion {
    /// Picks choice `index` of a multi-select question, or unpicks it; ignored when the
    /// question has no such choice.
    pub fn toggle(&mut self, index: u32) {
        if usize::try_from(index).map_or(true, |at| at >= self.choices.len()) {
            return;
        }
        match self.picked.binary_search(&index) {
            Ok(at) => {
                self.picked.remove(at);
            }
            Err(at) => self.picked.insert(at, index),
        }
    }

    /// The answer of the picked choices; `None` while nothing is picked.
    pub fn picks(&self) -> Option<Answer> {
        (self.multi_select && !self.picked.is_empty()).then(|| Answer::Choices {
            indices: self.picked.clone(),
        })
    }
}

/// Where an approval for a tool call stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolApproval {
    /// Nobody answered yet.
    Pending,
    /// Allowed: the tool ran.
    Allowed,
    /// Denied, or expired: the tool did not run.
    Denied,
}

/// One completed entry of the transcript.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    /// A transcript item, complete.
    Item(Item),
    /// Something the session went through that is not an item, as one line.
    Notice {
        /// The line.
        text: String,
        /// How loudly to show it.
        tone: Tone,
    },
    /// A turn ended without failing: the footer of the agent's reply.
    TurnEnded {
        /// Seconds from its start, when the start is known.
        took: Option<i64>,
        /// Whether it was interrupted.
        interrupted: bool,
    },
    /// A turn failed.
    TurnFailed {
        /// Which kind of failure.
        class: ErrorClass,
        /// What failed.
        message: String,
    },
    /// The session moved to another model, account, provider or permission mode.
    Switch(String),
    /// The session moved to this machine: it was forked from a session of `from_host`, whose
    /// name the transcript looks up.
    Forked {
        /// The host the original ran on.
        from_host: HostId,
    },
    /// An approval or question was answered, or expired.
    Resolved {
        /// An approval, rather than a question.
        approval: bool,
        /// What was decided, and by whom.
        text: String,
    },
    /// The session spawned a child for a task.
    Child {
        /// The child.
        session_id: SessionId,
        /// Its task.
        task: String,
    },
    /// A child finished a turn and reported back.
    Report {
        /// The child.
        session_id: SessionId,
        /// What it reported.
        summary: String,
    },
    /// A pull request was linked; shown as it stands now, from [`Session::prs`].
    Pr(u64),
}

/// How a notice is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Ordinary progress.
    Info,
    /// Waiting on the user.
    Attention,
}

impl Session {
    /// A session known only by id, until its first update.
    pub fn new(id: SessionId) -> Self {
        Self {
            id,
            loaded: false,
            repo: String::new(),
            worktree: String::new(),
            branch: String::new(),
            model: String::new(),
            parent: None,
            parent_host: None,
            task: None,
            title: None,
            status: SessionStatus::Idle,
            retry_at: None,
            entries: Vec::new(),
            streaming: Vec::new(),
            account_id: None,
            provider: None,
            permission_mode: PermissionMode::Ask,
            turn: None,
            turn_started: None,
            times: HashMap::new(),
            tool_approvals: HashMap::new(),
            approvals: Vec::new(),
            questions: Vec::new(),
            outbox: Vec::new(),
            prs: Vec::new(),
            not_backed_up: HashSet::new(),
            seq: 0,
        }
    }

    /// Folds in a subscription update.
    pub fn apply(&mut self, update: SessionUpdate) {
        self.loaded = true;
        for event in update.events {
            self.seq = event.seq;
            self.event(event);
        }
        self.streaming = update.streaming;
    }

    /// The name the session list shows: [`Session::name`], after the repo's name for a
    /// top-level session.
    pub fn title(&self) -> String {
        self.titled(false)
    }

    /// [`Session::title`] with only a branch's last part, for narrow screens.
    pub fn short_title(&self) -> String {
        self.titled(true)
    }

    fn titled(&self, short: bool) -> String {
        if self.task.is_some() || !self.loaded {
            return self.name(short);
        }
        let repo = self.repo.rsplit('/').find(|part| !part.is_empty());
        match repo {
            Some(repo) => format!("{repo} · {}", self.name(short)),
            None => self.name(short),
        }
    }

    /// What the session is called under its repo: its title, whoever chose it; else its task
    /// label; else its branch, without herder's `herder/` prefix (with `short`, only the
    /// branch's last part); else, for the branch herder made up from the session's id, a
    /// summary of its first prompt; the short id only when there is nothing else.
    pub fn name(&self, short: bool) -> String {
        if let Some((title, _)) = &self.title {
            return title.clone();
        }
        if let Some(task) = &self.task {
            return task.clone();
        }
        let slug = slug(&self.id);
        let branch = self.branch.strip_prefix("herder/").unwrap_or(&self.branch);
        if !branch.is_empty() && branch != slug {
            return match branch.rsplit('/').next() {
                Some(last) if short => last.to_owned(),
                _ => branch.to_owned(),
            };
        }
        self.entries
            .iter()
            .find_map(|entry| match entry {
                Entry::Item(Item {
                    body: ItemBody::UserMessage { text, .. },
                    ..
                }) => summary(text),
                _ => None,
            })
            .unwrap_or(slug)
    }

    /// Whether the session waits on a user: its status says so, its account needs logging in
    /// again, or an approval or question is put to the user.
    pub fn needs_user(&self) -> bool {
        matches!(
            self.status,
            SessionStatus::NeedsYou | SessionStatus::NeedsLogin
        ) || self.approvals.iter().any(|a| a.routed_to == Route::User)
            || self.questions.iter().any(|q| q.routed_to == Route::User)
    }

    fn event(&mut self, event: Event) {
        let notice = |text: String, tone| Entry::Notice { text, tone };
        let at = event.at;
        let entry = match event.body {
            EventBody::SessionCreated {
                repo,
                worktree,
                branch,
                model,
                parent,
                parent_host,
                task,
                provider,
                account_id,
                permission_mode,
                ..
            } => {
                self.account_id = Some(account_id);
                self.provider = Some(provider);
                self.permission_mode = permission_mode;
                self.repo = repo;
                self.worktree = worktree;
                self.branch = branch.unwrap_or_default();
                self.model = model;
                self.parent = parent;
                self.parent_host = parent_host;
                self.task = task;
                None
            }
            EventBody::SessionStatusChanged { status, retry_at } => {
                self.status = status;
                self.retry_at = retry_at;
                None
            }
            EventBody::BranchCheckedOut { branch } => {
                let text = format!("checked out {branch}");
                self.branch = branch;
                Some(notice(text, Tone::Info))
            }
            EventBody::ItemAdded { item } => {
                // The prompt's own item takes the place of its echo.
                if let ItemBody::UserMessage { text, .. } = &item.body
                    && item.parent_call_id.is_none()
                    && item.agent_message.is_none()
                    && item.follow_up.is_none()
                    && let Some(at) = self.outbox.iter().position(|sent| {
                        sent.text == *text && !matches!(sent.state, Delivery::Failed(_))
                    })
                {
                    self.outbox.remove(at);
                }
                self.times.insert(item.id.clone(), at);
                Some(Entry::Item(item))
            }
            EventBody::TurnStarted { turn_id } => {
                self.turn = Some(turn_id);
                self.turn_started = Some(at);
                None
            }
            EventBody::TurnCompleted { turn_id, .. } => {
                let took = self.turn_ended(&turn_id, at);
                Some(Entry::TurnEnded {
                    took,
                    interrupted: false,
                })
            }
            EventBody::TurnInterrupted { turn_id } => {
                let took = self.turn_ended(&turn_id, at);
                Some(Entry::TurnEnded {
                    took,
                    interrupted: true,
                })
            }
            EventBody::TurnFailed { turn_id, error } => {
                self.turn_ended(&turn_id, at);
                Some(Entry::TurnFailed {
                    class: error.class,
                    message: error.message,
                })
            }
            EventBody::ApprovalRequested {
                approval_id,
                tool_call_id,
                summary,
                routed_to,
                reason,
                secret_request,
                ..
            } => {
                let line = asked("approval", &summary, routed_to);
                self.tool_approvals
                    .insert(tool_call_id.clone(), ToolApproval::Pending);
                self.approvals.push(PendingApproval {
                    id: approval_id,
                    tool_call_id,
                    summary,
                    routed_to,
                    reason,
                    note: None,
                    since: at,
                    secret_request,
                });
                line
            }
            EventBody::ApprovalEscalated {
                approval_id,
                reason,
                note,
            } => {
                let line = escalated("approval", reason, note.as_deref());
                for approval in &mut self.approvals {
                    if approval.id == approval_id {
                        approval.routed_to = Route::User;
                        approval.reason = Some(reason);
                        approval.note.clone_from(&note);
                        approval.since = at;
                    }
                }
                Some(line)
            }
            EventBody::QuestionEscalated {
                question_id,
                reason,
                note,
            } => {
                let line = escalated("question", reason, note.as_deref());
                for question in &mut self.questions {
                    if question.id == question_id {
                        question.routed_to = Route::User;
                        question.reason = Some(reason);
                        question.note.clone_from(&note);
                        question.since = at;
                    }
                }
                Some(line)
            }
            EventBody::PermissionModeChanged { mode } => {
                self.permission_mode = mode;
                Some(Entry::Switch(format!("mode set to {}", mode_name(mode))))
            }
            EventBody::ApprovalResolved {
                approval_id,
                decision,
                answered_by,
            } => {
                let resolved = self
                    .approvals
                    .iter()
                    .position(|approval| approval.id == approval_id)
                    .map(|at| self.approvals.remove(at));
                let tool = resolved.as_ref().map(|approval| {
                    let state = match decision {
                        ApprovalOutcome::Allow => ToolApproval::Allowed,
                        ApprovalOutcome::Deny | ApprovalOutcome::Expired => ToolApproval::Denied,
                    };
                    self.tool_approvals
                        .insert(approval.tool_call_id.clone(), state);
                    self.tool_name(&approval.tool_call_id)
                        .unwrap_or_else(|| approval.summary.clone())
                });
                let decision = match decision {
                    ApprovalOutcome::Allow => "allowed",
                    ApprovalOutcome::Deny => "denied",
                    ApprovalOutcome::Expired => "expired",
                };
                let what =
                    tool.map_or_else(|| decision.to_owned(), |tool| format!("{decision} {tool}"));
                let text = match answered_by {
                    Answerer::Primary { .. } => format!("{what} by the primary session"),
                    Answerer::User => format!("{what} by you"),
                };
                Some(Entry::Resolved {
                    approval: true,
                    text,
                })
            }
            EventBody::QuestionAsked {
                question_id,
                turn_id,
                text,
                choices,
                multi_select,
                routed_to,
                reason,
            } => {
                let line = asked("question", &text, routed_to);
                self.questions.push(PendingQuestion {
                    id: question_id,
                    turn_id,
                    text,
                    choices,
                    multi_select,
                    picked: Vec::new(),
                    routed_to,
                    reason,
                    note: None,
                    since: at,
                });
                line
            }
            EventBody::QuestionAnswered {
                question_id,
                answer,
                answered_by,
            } => {
                let asked = self.questions.iter().position(|q| q.id == question_id);
                let asked = asked.map(|at| self.questions.remove(at));
                let answer = match answer {
                    Answer::Text { text } => text,
                    Answer::Choice { index } => choice_label(asked.as_ref(), index),
                    Answer::Choices { indices } => indices
                        .into_iter()
                        .map(|index| choice_label(asked.as_ref(), index))
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                let by = match answered_by {
                    Answerer::Primary { .. } => "the primary session",
                    Answerer::User => "you",
                };
                let text = match asked {
                    Some(asked) => format!("{} · {answer} · by {by}", first_line(&asked.text)),
                    None => format!("answered {answer} · by {by}"),
                };
                Some(Entry::Resolved {
                    approval: false,
                    text,
                })
            }
            EventBody::ChildSpawned {
                child_session_id,
                task,
                ..
            } => Some(Entry::Child {
                session_id: child_session_id,
                task,
            }),
            EventBody::ChildReported {
                child_session_id,
                summary,
                ..
            } => Some(Entry::Report {
                session_id: child_session_id,
                summary,
            }),
            EventBody::ModelSwitched { model } => {
                let text = format!("switched to {model}");
                self.model = model;
                Some(Entry::Switch(text))
            }
            // A switch nobody asked for is a failover from an account that hit its limit.
            EventBody::AccountSwitched { account_id } => {
                let text = match event.by {
                    Some(_) => format!("switched to {account_id}"),
                    None => format!("failed over to {account_id}: the last account hit its limit"),
                };
                self.account_id = Some(account_id);
                Some(Entry::Switch(text))
            }
            EventBody::ProviderSwitched {
                provider,
                account_id,
                model,
            } => {
                let to = format!("{account_id} · {model} (transcript replayed)");
                let text = match event.by {
                    Some(_) => format!("switched to {to}"),
                    None => format!("failed over to {to}"),
                };
                self.account_id = Some(account_id);
                self.provider = Some(provider);
                self.model = model;
                Some(Entry::Switch(text))
            }
            EventBody::PrLinked { pr } => {
                let number = pr.number;
                self.track(pr);
                Some(Entry::Pr(number))
            }
            EventBody::PrUpdated { pr } => {
                self.track(pr);
                None
            }
            EventBody::PrUnlinked { number } => {
                self.prs.retain(|pr| pr.number != number);
                Some(notice(
                    format!("pull request #{number} unlinked"),
                    Tone::Info,
                ))
            }
            EventBody::TitleChanged { title, source } => {
                self.title = Some((title, source));
                None
            }
            EventBody::SummaryChanged { .. } => None,
            EventBody::SessionPromoted { .. } => {
                self.parent = None;
                self.parent_host = None;
                Some(notice("Promoted to its own session".into(), Tone::Info))
            }
            EventBody::SessionForked { from_host, .. } => Some(Entry::Forked { from_host }),
            EventBody::ArtifactPublished {
                title,
                url,
                expires_at,
                ..
            } => {
                let link = match url {
                    Some(_) if expires_at.is_some_and(|expires| expires <= Timestamp::now()) => {
                        "link expired".to_owned()
                    }
                    Some(url) => url,
                    None => "private, no link".to_owned(),
                };
                Some(notice(format!("artifact: {title} · {link}"), Tone::Info))
            }
            // Chat threads are badged by the apps; the TUI shows nothing for them.
            EventBody::ThreadLinked { .. } | EventBody::Unknown => None,
        };
        self.entries.extend(entry);
    }

    /// Ends `turn_id` at `at`; returns how many seconds it took, when its start is known.
    fn turn_ended(&mut self, turn_id: &TurnId, at: Timestamp) -> Option<i64> {
        let mut took = None;
        if self.turn.as_ref() == Some(turn_id) {
            self.turn = None;
            took = self
                .turn_started
                .take()
                .map(|start| at.as_second() - start.as_second());
        }
        self.questions
            .retain(|question| question.turn_id != *turn_id);
        took
    }

    /// The name of the tool the call item `id` calls.
    pub fn tool_name(&self, id: &ItemId) -> Option<String> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Item(Item {
                id: item_id,
                body: ItemBody::ToolCall { name, .. },
                ..
            }) if item_id == id => Some(name.clone()),
            _ => None,
        })
    }

    /// Adds `pr`, or replaces the linked pull request with its number.
    fn track(&mut self, pr: PullRequest) {
        match self.prs.iter_mut().find(|known| known.number == pr.number) {
            Some(known) => *known = pr,
            None => self.prs.push(pr),
        }
    }
}

/// The transcript line for an approval or question put to the primary session first. One
/// put to the user has none: the request panel shows it until it is answered.
fn asked(what: &str, text: &str, routed_to: Route) -> Option<Entry> {
    (routed_to == Route::Primary).then(|| Entry::Notice {
        text: format!("{what} for the primary session: {}", first_line(text)),
        tone: Tone::Info,
    })
}

/// Choice `index` of `asked`, or its number when the question is not known.
fn choice_label(asked: Option<&PendingQuestion>, index: u32) -> String {
    asked
        .and_then(|q| q.choices.get(index as usize).cloned())
        .unwrap_or_else(|| format!("choice {}", u64::from(index) + 1))
}

/// The first non-blank line of `text`.
pub fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
}

/// The transcript line for a request the primary session handed to the user.
fn escalated(what: &str, reason: EscalationReason, note: Option<&str>) -> Entry {
    let mut text = format!("{what} escalated to you: {}", reason_text(reason));
    if let Some(note) = note {
        text.push_str(&format!("; the primary says: {note}"));
    }
    Entry::Notice {
        text,
        tone: Tone::Attention,
    }
}

/// Why a child's request is the user's, in words.
pub fn reason_text(reason: EscalationReason) -> &'static str {
    match reason {
        EscalationReason::MarkedByPrimary => "the primary session left it to you",
        EscalationReason::ExceedsAuthority => "beyond what the primary session may decide",
        EscalationReason::Timeout => "the primary session did not answer in time",
    }
}

/// A permission mode as typed in the palette and shown in the session view.
pub fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "read_only",
        PermissionMode::Ask => "ask",
        PermissionMode::AutoEdit => "auto_edit",
        PermissionMode::FullAccess => "full_access",
    }
}

/// Every permission mode, least permissive first.
pub const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AutoEdit,
    PermissionMode::FullAccess,
];

/// Characters a prompt's summary keeps.
const SUMMARY: usize = 40;

/// The short form of a session id that herder names its branches after: the id's last 8
/// characters, lowercased, as the daemon's worktrees do.
fn slug(id: &SessionId) -> String {
    let id = id.as_str();
    let start = id.char_indices().rev().nth(7).map_or(0, |(at, _)| at);
    id[start..].to_lowercase()
}

/// A prompt's first line, cut at a word to about [`SUMMARY`] characters; `None` for a blank
/// prompt.
fn summary(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    if line.chars().count() <= SUMMARY {
        return Some(line.to_owned());
    }
    let cut: String = line.chars().take(SUMMARY).collect();
    let words = match cut.rfind(' ') {
        Some(at) if cut[..at].chars().count() > SUMMARY / 2 => &cut[..at],
        _ => cut.as_str(),
    };
    Some(format!(
        "{}…",
        words.trim_end_matches([',', '.', ':', ';', ' '])
    ))
}

#[cfg(test)]
mod tests {
    use herder_protocol::{TurnError, TurnId};

    use super::*;
    use crate::fake::{added, assistant, created, item, status, update};

    #[test]
    fn a_summary_keeps_about_its_length_in_characters_not_bytes() {
        let prompt = format!("{} {}", "д".repeat(11), "ж".repeat(40));
        let kept = summary(&prompt).unwrap_or_default();
        assert_eq!(kept.chars().count(), SUMMARY + 1);
        assert_eq!(
            summary("Fix the login redirect after the session expires"),
            Some("Fix the login redirect after the…".to_owned())
        );
    }

    #[test]
    fn events_fill_in_the_list_facts_and_the_transcript() {
        let mut session = Session::new(SessionId::new("s1"));
        assert_eq!(session.title(), "s1");
        session.apply(update(
            "s1",
            1,
            vec![
                created("herder/api", None, None),
                status(SessionStatus::Running),
                added("i1", assistant("Looking.")),
                EventBody::TurnFailed {
                    turn_id: TurnId::new("turn-1"),
                    error: TurnError {
                        class: ErrorClass::Transient,
                        message: "network".into(),
                    },
                },
                status(SessionStatus::NeedsYou),
            ],
            vec![item("i2", assistant("Ha"))],
        ));
        // herder's own branch prefix says nothing.
        assert_eq!(session.title(), "app · api");
        assert_eq!(session.status, SessionStatus::NeedsYou);
        assert_eq!(
            session.entries,
            [
                Entry::Item(item("i1", assistant("Looking."))),
                Entry::TurnFailed {
                    class: ErrorClass::Transient,
                    message: "network".into(),
                },
            ]
        );
        assert_eq!(session.streaming, [item("i2", assistant("Ha"))]);

        // Each update replaces the streaming list.
        session.apply(update("s1", 6, vec![], vec![]));
        assert!(session.streaming.is_empty());
    }

    #[test]
    fn turns_time_their_replies_and_approvals_mark_their_tool_calls() {
        use crate::fake::{approval, at, started};
        let mut session = Session::new(SessionId::new("s1"));
        session.apply(at(
            update(
                "s1",
                1,
                vec![started("turn-1"), approval("a1", "$ ls")],
                vec![],
            ),
            100,
        ));
        assert_eq!(
            session.tool_approvals.get(&ItemId::new("call-1")),
            Some(&ToolApproval::Pending)
        );
        // A request put to the user takes no transcript line: the panel shows it.
        assert!(session.entries.is_empty());
        session.apply(at(
            update(
                "s1",
                3,
                vec![
                    EventBody::ApprovalResolved {
                        approval_id: ApprovalId::new("a1"),
                        decision: ApprovalOutcome::Deny,
                        answered_by: Answerer::User,
                    },
                    EventBody::TurnInterrupted {
                        turn_id: TurnId::new("turn-1"),
                    },
                ],
                vec![],
            ),
            172,
        ));
        assert_eq!(
            session.tool_approvals.get(&ItemId::new("call-1")),
            Some(&ToolApproval::Denied)
        );
        assert_eq!(
            session.entries,
            [
                Entry::Resolved {
                    approval: true,
                    text: "denied $ ls by you".into(),
                },
                Entry::TurnEnded {
                    took: Some(72),
                    interrupted: true,
                },
            ]
        );
    }

    #[test]
    fn a_child_is_titled_by_its_task_and_knows_its_parent() {
        let mut session = Session::new(SessionId::new("s3"));
        session.apply(update(
            "s3",
            1,
            vec![created("herder/t", Some("s2"), Some("write the tests"))],
            vec![],
        ));
        assert_eq!(session.title(), "write the tests");
        assert_eq!(session.parent, Some(SessionId::new("s2")));
    }

    #[test]
    fn a_session_whose_account_needs_login_needs_the_user() {
        let mut session = Session::new(SessionId::new("s1"));
        session.apply(update(
            "s1",
            1,
            vec![
                created("herder/api", None, None),
                status(SessionStatus::NeedsLogin),
            ],
            vec![],
        ));
        assert!(session.needs_user());
    }

    #[test]
    fn an_escalation_puts_a_childs_request_to_the_user_with_why() {
        use crate::fake::{approval, at, question, to_primary};
        use herder_protocol::EscalationReason;

        let mut session = Session::new(SessionId::new("s3"));
        session.apply(at(
            update(
                "s3",
                1,
                vec![
                    created("herder/t", Some("s2"), Some("write the tests")),
                    to_primary(question("q1", "Which port?", &[])),
                    to_primary(approval("a1", "Edit src/lib.rs")),
                ],
                vec![],
            ),
            100,
        ));
        assert!(!session.needs_user());
        assert_eq!(session.questions[0].routed_to, Route::Primary);
        session.apply(at(
            update(
                "s3",
                4,
                vec![EventBody::QuestionEscalated {
                    question_id: QuestionId::new("q1"),
                    reason: EscalationReason::MarkedByPrimary,
                    note: Some("Your call.".into()),
                }],
                vec![],
            ),
            200,
        ));
        let question = &session.questions[0];
        assert_eq!(question.routed_to, Route::User);
        assert_eq!(question.reason, Some(EscalationReason::MarkedByPrimary));
        assert_eq!(question.note.as_deref(), Some("Your call."));
        assert_eq!(question.since, Timestamp::from_second(200).unwrap());
        assert!(session.needs_user());

        // The primary answers the approval.
        session.apply(update(
            "s3",
            5,
            vec![EventBody::ApprovalResolved {
                approval_id: ApprovalId::new("a1"),
                decision: ApprovalOutcome::Allow,
                answered_by: Answerer::Primary {
                    session_id: SessionId::new("s2"),
                },
            }],
            vec![],
        ));
        let notices: Vec<&str> = session
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Notice { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [
                "question for the primary session: Which port?",
                "approval for the primary session: Edit src/lib.rs",
                "question escalated to you: the primary session left it to you; \
                 the primary says: Your call.",
            ]
        );
        assert_eq!(
            session.entries.last(),
            Some(&Entry::Resolved {
                approval: true,
                text: "allowed Edit src/lib.rs by the primary session".into(),
            })
        );
    }

    #[test]
    fn a_question_the_primary_answered_says_so() {
        use crate::fake::{question, to_primary};
        let mut session = Session::new(SessionId::new("s3"));
        session.apply(update(
            "s3",
            1,
            vec![
                to_primary(question("q1", "Which port?", &["8080", "3000"])),
                EventBody::QuestionAnswered {
                    question_id: QuestionId::new("q1"),
                    answer: Answer::Choice { index: 1 },
                    answered_by: Answerer::Primary {
                        session_id: SessionId::new("s2"),
                    },
                },
            ],
            vec![],
        ));
        assert!(session.questions.is_empty());
        assert_eq!(
            session.entries.last(),
            Some(&Entry::Resolved {
                approval: false,
                text: "Which port? · 3000 · by the primary session".into(),
            })
        );
    }

    #[test]
    fn a_switch_nobody_asked_for_is_a_failover() {
        let mut session = Session::new(SessionId::new("s1"));
        let mut asked = update(
            "s1",
            1,
            vec![
                created("herder/t", None, None),
                EventBody::AccountSwitched {
                    account_id: AccountId::new("claude-work"),
                },
            ],
            vec![],
        );
        asked.events[1].by = Some(herder_protocol::UserId::new("ann"));
        session.apply(asked);
        session.apply(update(
            "s1",
            3,
            vec![EventBody::AccountSwitched {
                account_id: AccountId::new("claude-spare"),
            }],
            vec![],
        ));
        assert_eq!(
            session.entries,
            [
                Entry::Switch("switched to claude-work".into()),
                Entry::Switch("failed over to claude-spare: the last account hit its limit".into()),
            ]
        );
        assert_eq!(session.account_id, Some(AccountId::new("claude-spare")));
        assert_eq!(session.provider, Some(herder_protocol::Provider::Claude));
    }

    #[test]
    fn a_published_artifact_shows_its_link_until_it_expires() {
        let artifact = |title: &str, url: Option<&str>, expires_at: Option<&str>| {
            EventBody::ArtifactPublished {
                title: title.into(),
                attachment: herder_protocol::Attachment {
                    attachment_id: herder_protocol::AttachmentId::new("a1"),
                    media_type: herder_protocol::FILE_MEDIA_TYPE.into(),
                    size: 3,
                    name: Some("shot.png".into()),
                },
                version: None,
                url: url.map(str::to_owned),
                expires_at: expires_at.map(|at| at.parse().unwrap()),
            }
        };
        let mut session = Session::new(SessionId::new("s1"));
        session.apply(update(
            "s1",
            1,
            vec![
                artifact(
                    "Settings",
                    Some("https://krowk.com/a/1"),
                    Some("2999-01-01T00:00:00Z"),
                ),
                artifact(
                    "Old",
                    Some("https://krowk.com/a/2"),
                    Some("2020-01-01T00:00:00Z"),
                ),
                artifact("Report", None, None),
            ],
            vec![],
        ));
        let notice = |text: &str| Entry::Notice {
            text: text.into(),
            tone: Tone::Info,
        };
        assert_eq!(
            session.entries,
            [
                notice("artifact: Settings · https://krowk.com/a/1"),
                notice("artifact: Old · link expired"),
                notice("artifact: Report · private, no link"),
            ]
        );
    }

    #[test]
    fn a_fork_is_handed_off_from_its_host() {
        let mut session = Session::new(SessionId::new("s2"));
        session.apply(update(
            "s2",
            1,
            vec![
                created("herder/t", None, None),
                EventBody::SessionForked {
                    from_session: SessionId::new("s1"),
                    from_host: HostId::new("h1"),
                },
            ],
            vec![],
        ));
        assert_eq!(
            session.entries,
            [Entry::Forked {
                from_host: HostId::new("h1"),
            }]
        );
    }

    #[test]
    fn a_session_is_named_by_task_branch_first_prompt_then_id() {
        let mut session = Session::new(SessionId::new("01JABCDEFGHJKMNPEQ3Z0KAE"));
        session.loaded = true;
        session.repo = "/home/ann/src/app".into();
        // Only the id to go by: its short form, as herder's branches use.
        assert_eq!(session.name(false), "eq3z0kae");
        // The branch herder made up from the id says no more; the first prompt does.
        session.branch = "herder/eq3z0kae".into();
        session.entries.push(Entry::Item(item(
            "i1",
            ItemBody::UserMessage {
                text: "\n  Fix the login redirect after the session expires, and test it\nthanks"
                    .into(),
                attachments: Vec::new(),
            },
        )));
        assert_eq!(session.name(false), "Fix the login redirect after the…");
        assert_eq!(session.title(), "app · Fix the login redirect after the…");
        // A branch someone named, without herder's prefix; short, its last part.
        session.branch = "herder/feature/login".into();
        assert_eq!(session.name(false), "feature/login");
        assert_eq!(session.name(true), "login");
        // A task label wins.
        session.task = Some("write tests".into());
        assert_eq!(session.title(), "write tests");
        // A title wins over everything, an automatic one too.
        session.event(Event {
            session_id: session.id.clone(),
            seq: 9,
            at: Timestamp::UNIX_EPOCH,
            by: None,
            body: EventBody::TitleChanged {
                title: "Login redirect fix".into(),
                source: TitleSource::Auto,
            },
        });
        assert_eq!(session.title(), "Login redirect fix");
        assert_eq!(session.name(true), "Login redirect fix");
    }
}
