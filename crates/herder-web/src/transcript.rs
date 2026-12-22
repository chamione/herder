//! What a session's parts read from its transcript, in the Linux app's words: the checkpoint
//! rail's messages, find's matches, the inspector's activity and figures, the agents a session
//! started and how each stands, failed turns, its sub-agents, its pull requests and its queue.

use std::collections::BTreeMap;

use herder_protocol::{
    Account, CiStatus, ErrorClass, Item, ItemBody, ItemId, Mergeable, PrState, PromptId,
    PullRequest, QueuedPrompt, ReviewStatus, SessionHead, SessionId, SessionStatus,
};

use crate::session::{Entry, first_line};

/// A message of the person's, as a tick of the checkpoint rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// Its entry.
    pub entry: usize,
    /// The message, on one line.
    pub prompt: String,
    /// The agent's first reply to it, on one line.
    pub reply: Option<String>,
}

/// Whether `item` is part of a sub-agent's run, shown on its page rather than in the
/// transcript.
pub fn nested(item: &Item) -> bool {
    item.parent_call_id.is_some()
}

/// Every message the person sent, with the agent's first reply to it; herder's own follow-ups
/// are left out.
pub fn checkpoints(entries: &[Entry]) -> Vec<Checkpoint> {
    let mut out: Vec<Checkpoint> = Vec::new();
    for (at, entry) in entries.iter().enumerate() {
        let Entry::Item(item) = entry else { continue };
        if nested(item) {
            continue;
        }
        match &item.body {
            ItemBody::UserMessage { text, .. } if item.follow_up.is_none() => {
                out.push(Checkpoint {
                    entry: at,
                    prompt: flat(text),
                    reply: None,
                });
            }
            ItemBody::AssistantMessage { text } if !text.trim().is_empty() => {
                if let Some(last) = out.last_mut().filter(|last| last.reply.is_none()) {
                    last.reply = Some(flat(text));
                }
            }
            _ => {}
        }
    }
    out
}

/// `text` on one line: its lines trimmed, blank ones dropped, joined by a space.
fn flat(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The text find looks in for `entry`, folded parts included; empty for what the transcript
/// does not draw.
pub fn text(entry: &Entry) -> String {
    match entry {
        Entry::Item(item) if nested(item) => String::new(),
        Entry::Item(item) => match &item.body {
            ItemBody::UserMessage { text, .. }
            | ItemBody::AssistantMessage { text }
            | ItemBody::Reasoning { text } => text.clone(),
            ItemBody::ToolCall { name, input } => format!("{name} {input}"),
            ItemBody::ToolResult { output, .. } => output.clone(),
            ItemBody::Unknown => String::new(),
        },
        Entry::Notice { text, .. } | Entry::Switch(text) | Entry::Resolved { text, .. } => {
            text.clone()
        }
        Entry::TurnFailed { message, .. } => message.clone(),
        Entry::Child { task, .. } => task.clone(),
        Entry::Report { summary, .. } => summary.clone(),
        Entry::Artifact(artifact) => format!("{} {}", artifact.title, artifact.name),
        Entry::Pr(number) => format!("#{number}"),
        Entry::TurnEnded { .. } => String::new(),
    }
}

/// The entries whose text has `query`, ignoring case; none for an empty query.
pub fn matches(texts: &[String], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    texts
        .iter()
        .enumerate()
        .filter(|(_, text)| text.to_lowercase().contains(&query))
        .map(|(at, _)| at)
        .collect()
}

/// The match `by` (±1) from `current` among `matches`, wrapping; with none current, the
/// newest.
pub fn step(current: Option<usize>, by: isize, matches: &[usize]) -> Option<usize> {
    let last = matches.len().checked_sub(1)?;
    let Some(at) = current.and_then(|current| matches.iter().position(|&m| m == current)) else {
        return matches.get(last).copied();
    };
    let len = isize::try_from(matches.len()).ok()?;
    let to = (isize::try_from(at).ok()? + by).rem_euclid(len);
    matches.get(usize::try_from(to).ok()?).copied()
}

/// Something that happened in a turn, as the inspector's activity lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moment {
    /// A message, the person's or an agent's.
    Prompt {
        text: String,
        agent: bool,
    },
    /// The tools the agent called, with how many times each, most used first.
    Tools(Vec<(String, usize)>),
    Completed(Option<i64>),
    Interrupted(Option<i64>),
    Failed(String),
    Switched(String),
    Resolved(String),
    Spawned(String),
    Reported(String),
    Pr(u64),
}

/// A turn's moments; the moments before the first message have no turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub turn: Option<usize>,
    pub moments: Vec<Moment>,
}

/// The session's turns, oldest first, each with what happened in it.
pub fn groups(entries: &[Entry]) -> Vec<Group> {
    let mut groups = vec![Group {
        turn: None,
        moments: Vec::new(),
    }];
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    let mut turns = 0;
    let flush = |tools: &mut BTreeMap<String, usize>, group: &mut Group| {
        if tools.is_empty() {
            return;
        }
        let mut counted: Vec<(String, usize)> = std::mem::take(tools).into_iter().collect();
        counted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        group.moments.push(Moment::Tools(counted));
    };
    for entry in entries {
        let moment = match entry {
            Entry::Item(item) if nested(item) => None,
            Entry::Item(item) => match &item.body {
                ItemBody::UserMessage { text, .. } => {
                    if let Some(group) = groups.last_mut() {
                        flush(&mut tools, group);
                    }
                    turns += 1;
                    groups.push(Group {
                        turn: Some(turns),
                        moments: Vec::new(),
                    });
                    Some(Moment::Prompt {
                        text: first_line(text).to_owned(),
                        agent: item.agent_message.is_some() || item.follow_up.is_some(),
                    })
                }
                ItemBody::ToolCall { name, .. } => {
                    *tools.entry(name.clone()).or_default() += 1;
                    None
                }
                _ => None,
            },
            Entry::TurnEnded {
                took, interrupted, ..
            } => Some(if *interrupted {
                Moment::Interrupted(*took)
            } else {
                Moment::Completed(*took)
            }),
            Entry::TurnFailed { class, message } => {
                Some(Moment::Failed(failure_summary(*class, message)))
            }
            Entry::Switch(text) => Some(Moment::Switched(text.clone())),
            Entry::Resolved { text, .. } => Some(Moment::Resolved(text.clone())),
            Entry::Child { task, .. } => Some(Moment::Spawned(first_line(task).to_owned())),
            Entry::Report { summary, .. } => Some(Moment::Reported(preview(summary))),
            Entry::Pr(number) => Some(Moment::Pr(*number)),
            Entry::Notice { .. } | Entry::Artifact(_) => None,
        };
        let Some(moment) = moment else { continue };
        let Some(group) = groups.last_mut() else {
            continue;
        };
        if !matches!(moment, Moment::Prompt { .. }) {
            flush(&mut tools, group);
        }
        group.moments.push(moment);
    }
    if let Some(group) = groups.last_mut() {
        flush(&mut tools, group);
    }
    groups.retain(|group| group.turn.is_some() || !group.moments.is_empty());
    groups
}

/// A session's figures, as the inspector's details show them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Every message the agent was sent.
    pub turns: usize,
    pub completed: usize,
    pub interrupted: usize,
    pub failed: usize,
    /// The person's own messages.
    pub prompts: usize,
    /// Seconds the agent worked, over every turn that ended.
    pub working: i64,
    /// Each tool, with how many calls, most used first.
    pub tools: Vec<(String, usize)>,
}

impl Stats {
    /// Every tool call.
    pub fn calls(&self) -> usize {
        self.tools.iter().map(|(_, n)| n).sum()
    }
}

/// The figures of `entries`.
pub fn stats(entries: &[Entry]) -> Stats {
    let mut stats = Stats::default();
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    for entry in entries {
        match entry {
            Entry::Item(item) if nested(item) => {}
            Entry::Item(item) => match &item.body {
                ItemBody::UserMessage { .. } => {
                    stats.turns += 1;
                    if item.agent_message.is_none() && item.follow_up.is_none() {
                        stats.prompts += 1;
                    }
                }
                ItemBody::ToolCall { name, .. } => *tools.entry(name.clone()).or_default() += 1,
                _ => {}
            },
            Entry::TurnEnded {
                took, interrupted, ..
            } => {
                if *interrupted {
                    stats.interrupted += 1;
                } else {
                    stats.completed += 1;
                }
                stats.working += took.unwrap_or(0);
            }
            Entry::TurnFailed { .. } => stats.failed += 1,
            _ => {}
        }
    }
    stats.tools = tools.into_iter().collect();
    stats
        .tools
        .sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    stats
}

/// How an agent a session started stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Progress {
    NeedsYou,
    Running,
    Waiting,
    Failed,
    Done,
    Idle,
    Archived,
    Moved,
}

impl Progress {
    /// How the child `head` stands; idle once it went idle, since that ends its task.
    pub fn of(head: Option<&SessionHead>) -> Self {
        match head.map(|head| head.status) {
            Some(SessionStatus::Running) => Self::Running,
            Some(SessionStatus::WaitingForCapacity) => Self::Waiting,
            Some(SessionStatus::NeedsYou | SessionStatus::NeedsLogin) => Self::NeedsYou,
            Some(SessionStatus::Error) => Self::Failed,
            Some(SessionStatus::Archived) => Self::Archived,
            Some(SessionStatus::Moved) => Self::Moved,
            Some(SessionStatus::Idle) => Self::Done,
            _ => Self::Idle,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::Running => "Running",
            Self::Waiting => "Waiting for a free slot",
            Self::Failed => "Failed",
            Self::Done => "Done",
            Self::Idle => "Idle",
            Self::Archived => "Archived",
            Self::Moved => "Moved",
        }
    }

    /// Its word in a count: "2 running".
    fn word(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::NeedsYou => "needs you",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Archived => "archived",
            Self::Moved => "moved",
        }
    }

    /// Its class, for its dot's colour.
    pub fn class(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::NeedsYou => "needs-you",
            Self::Done => "done",
            Self::Failed => "failed",
            _ => "idle",
        }
    }
}

/// How agents stand, counted: "1 needs you · 2 running · 1 done".
pub fn summary(progress: &[Progress]) -> String {
    let mut counts: BTreeMap<Progress, usize> = BTreeMap::new();
    for p in progress {
        *counts.entry(*p).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(p, n)| format!("{n} {}", p.word()))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The first line of a report worth showing: its first line that is not a heading, else its
/// first heading's text.
pub fn preview(summary: &str) -> String {
    let lines = || {
        summary
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
    };
    lines()
        .find(|line| !line.starts_with('#'))
        .or_else(|| {
            lines()
                .next()
                .map(|line| line.trim_start_matches('#').trim())
        })
        .unwrap_or("")
        .to_owned()
}

/// The children of a run of `Entry::Child` entries starting at `at`, in spawn order; `None`
/// when the entry before it is a child too, so the run's first entry draws it.
pub fn children_run(entries: &[Entry], at: usize) -> Option<Vec<(SessionId, String)>> {
    let child = |entry: &Entry| match entry {
        Entry::Child { session_id, task } => Some((session_id.clone(), task.clone())),
        _ => None,
    };
    if at > 0 && entries.get(at - 1).and_then(child).is_some() {
        return None;
    }
    Some(entries[at..].iter().map_while(child).collect())
}

/// Whether the report at `at` stands on its own: it is its child's latest and the child
/// failed.
pub fn report_stands(entries: &[Entry], at: usize, failed: impl Fn(&SessionId) -> bool) -> bool {
    let Some(Entry::Report { session_id, .. }) = entries.get(at) else {
        return false;
    };
    let latest = !entries[at + 1..].iter().any(
        |entry| matches!(entry, Entry::Report { session_id: later, .. } if later == session_id),
    );
    latest && failed(session_id)
}

/// The children of a run of plain reports starting at `at`, in order, each once; `None` when
/// the entry before it is one of the run, so the run's first entry draws it.
pub fn reports_run(
    entries: &[Entry],
    at: usize,
    failed: impl Fn(&SessionId) -> bool,
) -> Option<Vec<SessionId>> {
    let plain = |at: usize| match entries.get(at) {
        Some(Entry::Report { session_id, .. }) if !report_stands(entries, at, &failed) => {
            Some(session_id.clone())
        }
        _ => None,
    };
    plain(at)?;
    if at > 0 && plain(at - 1).is_some() {
        return None;
    }
    let mut children: Vec<SessionId> = Vec::new();
    for child in (at..entries.len()).map_while(plain) {
        if !children.contains(&child) {
            children.push(child);
        }
    }
    Some(children)
}

/// The reports of `child`, newest first.
pub fn reports(entries: &[Entry], child: &SessionId) -> Vec<String> {
    entries
        .iter()
        .rev()
        .filter_map(|entry| match entry {
            Entry::Report {
                session_id,
                summary,
            } if session_id == child => Some(summary.clone()),
            _ => None,
        })
        .collect()
}

/// Every child the session started, in spawn order.
pub fn children(entries: &[Entry]) -> Vec<(SessionId, String)> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Child { session_id, task } => Some((session_id.clone(), task.clone())),
            _ => None,
        })
        .collect()
}

/// A failed turn, in a few words.
pub fn failure_summary(class: ErrorClass, message: &str) -> String {
    match class {
        ErrorClass::LimitReached => {
            let resets = message
                .find("resets")
                .map(|at| first_line(&message[at..]).trim_end_matches('.').to_owned());
            match resets {
                Some(resets) => format!("usage limit reached · {resets}"),
                None => "usage limit reached".to_owned(),
            }
        }
        ErrorClass::Auth => "the account needs signing in again".to_owned(),
        ErrorClass::Unreachable => "the account's endpoint could not be reached".to_owned(),
        _ => {
            let line = first_line(message.split(" · ").next().unwrap_or(message));
            match line.char_indices().nth(100) {
                Some((cut, _)) => format!("{}…", &line[..cut]),
                None => line.to_owned(),
            }
        }
    }
}

/// What came of a failed turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Nothing yet: the card stands.
    Standing,
    /// A later turn ended.
    Resumed,
    /// The session moved to another account or model.
    Switched,
    /// The person sent a message again.
    Retried,
}

/// A failed turn as the transcript draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub class: ErrorClass,
    pub message: String,
    /// How many times it failed so in a row.
    pub count: usize,
    /// The person's last message before it, which Retry sends again.
    pub prompt: Option<String>,
    pub resolution: Resolution,
}

impl Failure {
    /// The quiet line it leaves in the transcript once it is resolved or closed.
    pub fn line(&self) -> String {
        let mut line = if self.class == ErrorClass::Auth && self.resolution == Resolution::Resumed {
            "Signed in again · resumed".to_owned()
        } else {
            let mut line = format!(
                "Turn failed: {}",
                failure_summary(self.class, &self.message)
            );
            match self.resolution {
                Resolution::Retried => line.push_str(" · retried"),
                Resolution::Switched => line.push_str(" · continued on another account"),
                _ => {}
            }
            line
        };
        if self.count > 1 {
            line.push_str(&format!(" ×{}", self.count));
        }
        line
    }
}

/// The failed turn at `at`, with the repeats before it folded in; `None` when a later repeat
/// draws it, or `at` is no failed turn.
pub fn failure(entries: &[Entry], at: usize) -> Option<Failure> {
    let Some(Entry::TurnFailed { class, message }) = entries.get(at) else {
        return None;
    };
    let same = |entry: &Entry| matches!(entry, Entry::TurnFailed { class: c, message: m } if c == class && failure_summary(*c, m) == failure_summary(*class, message));
    // A later repeat, with no turn ending between, draws it.
    for entry in &entries[at + 1..] {
        if same(entry) {
            return None;
        }
        if matches!(entry, Entry::TurnEnded { .. } | Entry::TurnFailed { .. }) {
            break;
        }
    }
    let mut count = 1;
    for entry in entries[..at].iter().rev() {
        if same(entry) {
            count += 1;
        } else if matches!(entry, Entry::TurnEnded { .. } | Entry::TurnFailed { .. }) {
            break;
        }
    }
    let prompt = entries[..at].iter().rev().find_map(|entry| match entry {
        Entry::Item(Item {
            body: ItemBody::UserMessage { text, .. },
            parent_call_id: None,
            ..
        }) => Some(text.clone()),
        _ => None,
    });
    let resolution = entries[at + 1..]
        .iter()
        .find_map(|entry| match entry {
            Entry::TurnEnded { .. } => Some(Resolution::Resumed),
            Entry::Switch(_) => Some(Resolution::Switched),
            Entry::Item(Item {
                body: ItemBody::UserMessage { .. },
                parent_call_id: None,
                ..
            }) => Some(Resolution::Retried),
            _ => None,
        })
        .unwrap_or(Resolution::Standing);
    Some(Failure {
        class: *class,
        message: message.clone(),
        count,
        prompt,
        resolution,
    })
}

/// Another account of `provider` to continue on: signed in, under its limits, not a
/// fallback first, the least used first.
pub fn alternative<'a>(
    accounts: &'a [Account],
    provider: &herder_protocol::Provider,
    current: Option<&herder_protocol::AccountId>,
) -> Option<&'a Account> {
    let used = |account: &Account| -> f64 {
        account
            .usage
            .iter()
            .map(|window| window.used_percent)
            .fold(0.0, f64::max)
    };
    accounts
        .iter()
        .filter(|a| &a.provider == provider && Some(&a.account_id) != current)
        .filter(|a| a.needs_login.is_none() && used(a) < 100.0)
        .min_by(|a, b| {
            a.fallback
                .cmp(&b.fallback)
                .then(used(a).total_cmp(&used(b)))
        })
}

/// How a sub-agent's run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Ok,
    Failed,
    /// It ended without a result herder saw.
    Unknown,
}

/// A sub-agent the vendor CLI ran inside the session (its `Agent` or `Task` tool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubAgent {
    /// The call's item.
    pub call: ItemId,
    /// What it was asked to do, in a few words.
    pub description: Option<String>,
    /// Its kind (`subagent_type`).
    pub kind: Option<String>,
    pub model: Option<String>,
    /// The task it was given.
    pub prompt: String,
    /// Whether it runs in the background, reporting to the conversation later.
    pub background: bool,
    /// The entries of its own run.
    pub items: Vec<usize>,
    /// Its result, and whether it failed.
    pub result: Option<(String, bool)>,
    pub outcome: Outcome,
}

impl SubAgent {
    pub fn title(&self) -> String {
        self.description
            .clone()
            .or_else(|| self.kind.clone())
            .unwrap_or_else(|| "Sub-agent".to_owned())
    }

    /// Its badge and its state, in words.
    pub fn state(&self) -> (&'static str, &'static str) {
        match (self.outcome, self.background) {
            (Outcome::Running, true) => ("Background", "Running in the background"),
            (Outcome::Running, false) => ("Running", "Working"),
            (Outcome::Ok, _) => ("Completed", "Completed"),
            (Outcome::Failed, _) => ("Failed", "Failed"),
            (Outcome::Unknown, true) => ("Background", "In the background"),
            (Outcome::Unknown, false) => ("Stopped", "Stopped without a result"),
        }
    }
}

/// Whether a tool call named `name` runs a sub-agent.
pub fn runs_agent(name: &str) -> bool {
    matches!(name.to_lowercase().as_str(), "agent" | "task")
}

/// Whether `output` only says a background agent was launched.
fn launched(output: &str) -> bool {
    output.starts_with("Async agent launched")
        || (output.contains("\nagentId: ") && output.contains("\noutput_file: "))
}

/// The sub-agent the tool call `call` ran, as `entries` have it; `turn_running` says whether
/// the call's turn still runs.
pub fn sub_agent(entries: &[Entry], call: &ItemId, turn_running: bool) -> Option<SubAgent> {
    let input = entries.iter().find_map(|entry| match entry {
        Entry::Item(Item {
            id,
            body: ItemBody::ToolCall { name, input },
            ..
        }) if id == call && runs_agent(name) => Some(input.clone()),
        _ => None,
    })?;
    let field = |key: &str| {
        input
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .filter(|value| !value.trim().is_empty())
    };
    let mut background = input
        .get("run_in_background")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let mut items = Vec::new();
    let mut results: Vec<(String, bool)> = Vec::new();
    for (at, entry) in entries.iter().enumerate() {
        let Entry::Item(item) = entry else { continue };
        if item.parent_call_id.as_ref() == Some(call) {
            items.push(at);
        }
        if let ItemBody::ToolResult {
            call_id,
            output,
            is_error,
        } = &item.body
            && call_id == call
        {
            results.push((output.clone(), *is_error));
        }
    }
    let first = results.first().cloned();
    if first.as_ref().is_some_and(|(output, _)| launched(output)) {
        background = true;
    }
    // A background launch's own result says only that it started; a later one is its end.
    let result = if background {
        results.into_iter().find(|(output, _)| !launched(output))
    } else {
        first
    };
    let outcome = match &result {
        Some((_, true)) => Outcome::Failed,
        Some(_) => Outcome::Ok,
        None if turn_running => Outcome::Running,
        None => Outcome::Unknown,
    };
    Some(SubAgent {
        call: call.clone(),
        description: field("description"),
        kind: field("subagent_type"),
        model: field("model"),
        prompt: field("prompt").unwrap_or_default(),
        background,
        items,
        result,
        outcome,
    })
}

/// Whether `pr` is still open, as a draft or for review.
pub fn pr_live(pr: &PullRequest) -> bool {
    matches!(pr.state, PrState::Open | PrState::Draft)
}

/// `prs`, the live ones first, else in the order they were linked.
pub fn prs_ordered(prs: &[PullRequest]) -> Vec<PullRequest> {
    let mut ordered = prs.to_vec();
    ordered.sort_by_key(|pr| !pr_live(pr));
    ordered
}

/// A pull request's state, in a word.
pub fn pr_state(pr: &PullRequest) -> &'static str {
    match pr.state {
        PrState::Open => "open",
        PrState::Draft => "draft",
        PrState::Merged => "merged",
        PrState::Closed => "closed",
    }
}

/// How a check of a pull request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Bad,
    Wait,
    Unknown,
}

impl Mark {
    pub fn class(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Bad => "bad",
            Self::Wait => "wait",
            Self::Unknown => "unknown",
        }
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Self::Ok => "✓",
            Self::Bad => "✗",
            Self::Wait => "…",
            Self::Unknown => "?",
        }
    }
}

/// A live pull request's checks: its CI, its review and whether it merges, each a mark and a
/// word.
pub fn pr_checks(pr: &PullRequest) -> Vec<(Mark, &'static str)> {
    if !pr_live(pr) {
        return Vec::new();
    }
    let mut checks = vec![match pr.ci {
        CiStatus::Passing => (Mark::Ok, "ci"),
        CiStatus::Failing => (Mark::Bad, "ci"),
        CiStatus::Pending => (Mark::Wait, "ci"),
        _ => (Mark::Unknown, "ci"),
    }];
    match pr.review {
        ReviewStatus::Approved => checks.push((Mark::Ok, "approved")),
        ReviewStatus::ChangesRequested => checks.push((Mark::Bad, "changes")),
        ReviewStatus::Required => checks.push((Mark::Wait, "review")),
        _ => {}
    }
    checks.push(match pr.mergeable {
        Mergeable::Clean => (Mark::Ok, "merge"),
        Mergeable::Conflicting => (Mark::Bad, "conflict"),
        _ => (Mark::Unknown, "merge"),
    });
    checks
}

/// A pull request's number from what the person typed: `123`, `#123` or its link.
pub fn pr_number(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = match text.find("/pull/") {
        Some(at) => &text[at + "/pull/".len()..],
        None => text.strip_prefix('#').unwrap_or(text),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 || (end < digits.len() && !text.contains("/pull/")) {
        return None;
    }
    digits[..end].parse().ok().filter(|&n| n > 0)
}

/// The queued messages that merge into one: the person's own, from the same sender as the
/// first of them, when there are two or more.
pub fn mergeable(queue: &[QueuedPrompt]) -> Vec<PromptId> {
    let Some(first) = queue.iter().find(|q| q.agent_message.is_none()) else {
        return Vec::new();
    };
    let ids: Vec<PromptId> = queue
        .iter()
        .filter(|q| q.agent_message.is_none() && q.by == first.by)
        .map(|q| q.prompt_id.clone())
        .collect();
    if ids.len() < 2 { Vec::new() } else { ids }
}

/// The queued message at `from` moved to before the one at `to` (an index from before the
/// move; past the end moves it last): its id and the id it runs before. `None` when it would
/// not move.
pub fn moved(from: usize, to: usize, ids: &[PromptId]) -> Option<(PromptId, Option<PromptId>)> {
    if from >= ids.len() || to > ids.len() || to == from || to == from + 1 {
        return None;
    }
    Some((ids[from].clone(), ids.get(to).cloned()))
}

/// Who sent a queued message from another session: its title, else its task, else its id's
/// end.
pub fn sender(heads: &[SessionHead], id: &SessionId) -> String {
    heads
        .iter()
        .find(|head| &head.session_id == id)
        .and_then(|head| head.title.clone().or_else(|| head.task.clone()))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| {
            let id = id.as_str();
            let tail: String = id
                .chars()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("Session …{tail}")
        })
}

/// Bytes, as a person reads a size: "512 B", "340 KB", "1.2 MB".
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let shown = if value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    format!("{} {}", shown.trim_end_matches(".0"), UNITS[unit])
}

/// How an artifact shows, by its name's extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactKind {
    Image,
    Video,
    /// A web page, or what its machine renders as one (Markdown, React).
    Page,
    Pdf,
    Text,
    File,
}

/// The kind of the artifact named `name`.
pub fn artifact_kind(name: &str) -> ArtifactKind {
    let ext = extension(name);
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" => ArtifactKind::Image,
        "mp4" | "m4v" | "mov" | "webm" => ArtifactKind::Video,
        "html" | "htm" | "svg" | "md" | "markdown" | "tsx" | "jsx" => ArtifactKind::Page,
        "pdf" => ArtifactKind::Pdf,
        "txt" | "log" | "json" | "csv" | "diff" | "patch" | "xml" | "yaml" | "yml" | "toml"
        | "rs" | "py" | "js" | "ts" | "go" | "swift" | "sh" | "css" | "sql" | "rb" | "java"
        | "kt" | "c" | "h" | "cpp" => ArtifactKind::Text,
        _ => ArtifactKind::File,
    }
}

/// Whether its machine renders the artifact named `name` into a page (Markdown, React), as
/// the hub's viewer previews it.
pub fn rendered(name: &str) -> bool {
    matches!(extension(name).as_str(), "md" | "markdown" | "tsx" | "jsx")
}

/// `name`'s extension, lowercased.
pub fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use herder_protocol::{EventBody, ItemId, TurnId, UserId};

    use super::*;
    use crate::session::Session;
    use crate::session::tests::{created, events, item};

    fn session(bodies: Vec<(Option<&str>, EventBody)>) -> Session {
        let mut session = Session::default();
        session.apply(&events(bodies));
        session
    }

    fn user(id: &str, text: &str) -> EventBody {
        item(
            id,
            ItemBody::UserMessage {
                text: text.into(),
                attachments: Vec::new(),
            },
        )
    }

    fn reply(id: &str, text: &str) -> EventBody {
        item(id, ItemBody::AssistantMessage { text: text.into() })
    }

    fn nested_item(id: &str, parent: &str, body: ItemBody) -> EventBody {
        EventBody::ItemAdded {
            item: Item {
                agent_message: None,
                follow_up: None,
                parent_call_id: Some(ItemId::new(parent)),
                id: ItemId::new(id),
                turn_id: TurnId::new("t1"),
                body,
            },
        }
    }

    #[test]
    fn each_message_is_a_checkpoint_with_the_first_reply() {
        let s = session(vec![
            (None, created()),
            (Some("u"), user("i1", "Fix the\n\n  login page")),
            (None, reply("i2", "")),
            (None, reply("i3", "Fixed it.\nTests pass.")),
            (None, reply("i4", "Anything else?")),
            (Some("u"), user("i5", "Ship it")),
        ]);
        let ticks = checkpoints(&s.entries);
        assert_eq!(
            ticks,
            [
                Checkpoint {
                    entry: 0,
                    prompt: "Fix the login page".into(),
                    reply: Some("Fixed it. Tests pass.".into()),
                },
                Checkpoint {
                    entry: 4,
                    prompt: "Ship it".into(),
                    reply: None,
                },
            ]
        );
    }

    #[test]
    fn find_steps_from_the_newest_match_and_wraps() {
        let texts: Vec<String> = ["Login", "logout", "nothing", "LOG"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let found = matches(&texts, " log ");
        assert_eq!(found, [0, 1, 3]);
        assert!(matches(&texts, "  ").is_empty());
        assert_eq!(step(None, -1, &found), Some(3));
        assert_eq!(step(Some(3), -1, &found), Some(1));
        assert_eq!(step(Some(0), -1, &found), Some(3));
        assert_eq!(step(Some(3), 1, &found), Some(0));
        assert_eq!(step(Some(2), 1, &found), Some(3));
        assert_eq!(step(None, 1, &[]), None);
    }

    #[test]
    fn the_inspector_groups_moments_by_turn_and_counts_tools() {
        let call = |id: &str, name: &str| {
            item(
                id,
                ItemBody::ToolCall {
                    name: name.into(),
                    input: serde_json::json!({}),
                },
            )
        };
        let s = session(vec![
            (None, created()),
            (
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t1"),
                },
            ),
            (Some("u"), user("i1", "Fix it\nplease")),
            (None, call("c1", "Read")),
            (None, call("c2", "Edit")),
            (None, call("c3", "Read")),
            (
                None,
                EventBody::TurnCompleted {
                    turn_id: TurnId::new("t1"),
                    usage: None,
                },
            ),
        ]);
        let groups = groups(&s.entries);
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].moments,
            [
                Moment::Prompt {
                    text: "Fix it".into(),
                    agent: false
                },
                Moment::Tools(vec![("Read".into(), 2), ("Edit".into(), 1)]),
                Moment::Completed(Some(5)),
            ]
        );
        let stats = stats(&s.entries);
        assert_eq!(
            (stats.turns, stats.prompts, stats.completed, stats.calls()),
            (1, 1, 1, 3)
        );
    }

    #[test]
    fn children_run_together_and_count_by_state() {
        let spawn = |id: &str| EventBody::ChildSpawned {
            child_session_id: SessionId::new(id),
            host_id: None,
            task: format!("Task {id}"),
        };
        let report = |id: &str| EventBody::ChildReported {
            child_session_id: SessionId::new(id),
            turn_id: TurnId::new("t1"),
            summary: format!("# Done\nAll good in {id}"),
        };
        let s = session(vec![
            (None, created()),
            (None, spawn("c1")),
            (None, spawn("c2")),
            (None, report("c1")),
            (None, report("c2")),
            (None, report("c1")),
        ]);
        let run = children_run(&s.entries, 0).unwrap_or_default();
        assert_eq!(run.len(), 2);
        assert_eq!(children_run(&s.entries, 1), None);
        let ok = |_: &SessionId| false;
        assert_eq!(
            reports_run(&s.entries, 2, ok),
            Some(vec![SessionId::new("c1"), SessionId::new("c2")])
        );
        assert_eq!(reports_run(&s.entries, 3, ok), None);
        // A failed child's latest report stands on its own.
        let failed = |id: &SessionId| id.as_str() == "c1";
        assert!(report_stands(&s.entries, 4, failed));
        assert!(!report_stands(&s.entries, 2, failed));
        assert_eq!(reports(&s.entries, &SessionId::new("c1")).len(), 2);
        assert_eq!(preview("# Done\nAll good"), "All good");
        assert_eq!(preview("## Only a heading"), "Only a heading");
        assert_eq!(
            summary(&[
                Progress::Done,
                Progress::Running,
                Progress::NeedsYou,
                Progress::Running
            ]),
            "1 needs you · 2 running · 1 done"
        );
    }

    #[test]
    fn repeated_failures_fold_into_the_last_and_resolve() {
        let failed = |message: &str| EventBody::TurnFailed {
            turn_id: TurnId::new("t1"),
            error: herder_protocol::TurnError {
                class: ErrorClass::Transient,
                message: message.into(),
            },
        };
        let s = session(vec![
            (None, created()),
            (Some("u"), user("i1", "Do it")),
            (None, failed("The server broke. Try later")),
            (None, failed("The server broke. Try later")),
        ]);
        assert_eq!(failure(&s.entries, 1), None);
        let last = failure(&s.entries, 2).unwrap_or_else(|| panic!("a failure"));
        assert_eq!(last.count, 2);
        assert_eq!(last.prompt.as_deref(), Some("Do it"));
        assert_eq!(last.resolution, Resolution::Standing);
        assert_eq!(last.line(), "Turn failed: The server broke. Try later ×2");

        let s = session(vec![
            (None, created()),
            (Some("u"), user("i1", "Do it")),
            (None, failed("boom")),
            (Some("u"), user("i2", "Do it")),
        ]);
        let retried = failure(&s.entries, 1).unwrap_or_else(|| panic!("a failure"));
        assert_eq!(retried.resolution, Resolution::Retried);
        assert_eq!(retried.line(), "Turn failed: boom · retried");
        assert_eq!(
            failure_summary(ErrorClass::LimitReached, "Limit hit; resets at 5pm."),
            "usage limit reached · resets at 5pm"
        );
    }

    #[test]
    fn a_sub_agent_has_its_own_items_and_result() {
        let s = session(vec![
            (None, created()),
            (Some("u"), user("i1", "Look around")),
            (
                None,
                item(
                    "call",
                    ItemBody::ToolCall {
                        name: "Agent".into(),
                        input: serde_json::json!({
                            "description": "Survey the repo",
                            "subagent_type": "Explore",
                            "prompt": "List the crates",
                        }),
                    },
                ),
            ),
            (
                None,
                nested_item(
                    "n1",
                    "call",
                    ItemBody::AssistantMessage {
                        text: "Three crates.".into(),
                    },
                ),
            ),
            (
                None,
                item(
                    "res",
                    ItemBody::ToolResult {
                        call_id: ItemId::new("call"),
                        output: "web, core, daemon".into(),
                        is_error: false,
                    },
                ),
            ),
        ]);
        let agent = sub_agent(&s.entries, &ItemId::new("call"), true)
            .unwrap_or_else(|| panic!("a sub-agent"));
        assert_eq!(agent.title(), "Survey the repo");
        assert_eq!(agent.kind.as_deref(), Some("Explore"));
        assert_eq!(agent.items, [2]);
        assert_eq!(agent.outcome, Outcome::Ok);
        assert_eq!(agent.state(), ("Completed", "Completed"));
        // Its items are not the transcript's: no checkpoint, no find match.
        assert_eq!(text(&s.entries[2]), "");
        assert_eq!(checkpoints(&s.entries).len(), 1);
        assert!(sub_agent(&s.entries, &ItemId::new("i1"), true).is_none());
    }

    #[test]
    fn pull_requests_read_by_number_and_list_live_first() {
        assert_eq!(pr_number("123"), Some(123));
        assert_eq!(pr_number(" #42 "), Some(42));
        assert_eq!(
            pr_number("https://github.com/acme/app/pull/7/files"),
            Some(7)
        );
        assert_eq!(pr_number("0"), None);
        assert_eq!(pr_number("12a"), None);
        assert_eq!(pr_number(""), None);
        let pr = |number: u64, state: PrState| PullRequest {
            number,
            url: String::new(),
            title: String::new(),
            head_branch: None,
            head_sha: None,
            unresolved_threads: None,
            state,
            ci: CiStatus::Failing,
            review: ReviewStatus::Approved,
            mergeable: Mergeable::Conflicting,
        };
        let ordered: Vec<u64> = prs_ordered(&[pr(1, PrState::Merged), pr(2, PrState::Open)])
            .iter()
            .map(|pr| pr.number)
            .collect();
        assert_eq!(ordered, [2, 1]);
        assert_eq!(
            pr_checks(&pr(2, PrState::Open)),
            [
                (Mark::Bad, "ci"),
                (Mark::Ok, "approved"),
                (Mark::Bad, "conflict")
            ]
        );
        assert!(pr_checks(&pr(1, PrState::Merged)).is_empty());
    }

    #[test]
    fn the_persons_queued_messages_merge_and_move() {
        let queued = |id: &str, by: Option<&str>, agent: bool| QueuedPrompt {
            prompt_id: PromptId::new(id),
            text: id.into(),
            images: 0,
            files: 0,
            by: by.map(UserId::new),
            agent_message: agent.then(|| herder_protocol::AgentMessage {
                sender_session_id: SessionId::new("other"),
                message_id: "m".into(),
                hop_count: 1,
                permission_ceiling: herder_protocol::PermissionMode::Ask,
            }),
        };
        let queue = [
            queued("a", Some("u"), false),
            queued("b", None, true),
            queued("c", Some("u"), false),
        ];
        assert_eq!(mergeable(&queue), [PromptId::new("a"), PromptId::new("c")]);
        assert!(mergeable(&queue[..2]).is_empty());
        let ids: Vec<PromptId> = queue.iter().map(|q| q.prompt_id.clone()).collect();
        assert_eq!(
            moved(1, 0, &ids),
            Some((PromptId::new("b"), Some(PromptId::new("a"))))
        );
        assert_eq!(
            moved(0, 2, &ids),
            Some((PromptId::new("a"), Some(PromptId::new("c"))))
        );
        assert_eq!(moved(1, 3, &ids), Some((PromptId::new("b"), None)));
        assert_eq!(moved(0, 1, &ids), None);
        assert_eq!(
            sender(&[], &SessionId::new("01ABCDEFGH")),
            "Session …CDEFGH"
        );
    }

    #[test]
    fn sizes_and_kinds_read_as_on_the_mac() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(340_000), "340 KB");
        assert_eq!(size(1_200_000), "1.2 MB");
        assert_eq!(size(2_000_000), "2 MB");
        assert_eq!(artifact_kind("Plan.MD"), ArtifactKind::Page);
        assert!(rendered("plan.md"));
        assert_eq!(artifact_kind("shot.png"), ArtifactKind::Image);
        assert_eq!(artifact_kind("notes"), ArtifactKind::File);
    }
}
