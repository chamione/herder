//! Each person's personal agent, run by the hub (`docs/specs/personal-agent.md`, Decided in
//! P39.6).
//!
//! # One per person
//!
//! While the hub's Personal agent integration is on, every person on it has one personal
//! agent: a chat session on one of its owners' machines marked 24/7 that has the person on it,
//! marked as theirs. The integration is off until an owner turns it on
//! (`set_personal_agent_enabled`); while off no agent is placed. [`PersonalAgents::run`] looks
//! at each person every [`TICK`]. A person with no agent gets one: the hub picks the machine as
//! it places any session ([`Schedules::place_for`] among [`Machines::AlwaysOn`], with no
//! project), and sends it `start_personal_agent` with the
//! agent's first prompt, [`seed`]. A machine that refuses, or does not answer within
//! [`OFFER_TIMEOUT`], is passed over for a minute. While no machine fits, the person's agent
//! waits, with why.
//!
//! An agent whose machine has been disconnected for the grace period ([`GRACE`]) is placed
//! again, on another machine: the new session carries on from the ledger and memory, and is
//! seeded with the old one's recent conversation, condensed as a handoff condenses it
//! ([`crate::handoff::transcript`]). One its person archived is replaced at once, without the
//! old conversation. The agent the hub knows of is the newest session of the person's marked
//! as theirs in its index that is not archived or moved, so a hub restart finds it again.
//!
//! # Notes
//!
//! The agent hears about the work it runs from the hub, which sees every machine's journals as
//! they replicate ([`PersonalAgents::stored`]): about each session its person's ledger names
//! while the entry is active or blocked, and each of its helpers (its children). It gets a
//! note when such a session's turn ends, when it asks a question or an approval, and when its
//! person writes to it directly. Each note is an agent message from that session, delivered
//! to the agent's machine as a `session_message` from another machine is, keyed by the
//! session and the event's seq, so a batch sent again delivers nothing twice. The runs of
//! scheduled jobs its person created report to it the same way when they end. The hub keeps
//! each note in its database until the agent's machine says it took it: a note raised while
//! the machine is away, or while the agent is being placed again, goes to the agent once its
//! machine is back or it runs on another one.
//!
//! # Chats
//!
//! A person's message to a Slack or Telegram bot reaches their agent through the hub
//! ([`PersonalAgents::prompt`]): the bot's host sends it for the person, and the hub forwards it
//! to the agent's machine, which sends it to the agent as a prompt from the person. The hub
//! refuses it itself, with why, while the integration is off, while the agent waits for a machine, or
//! while its machine is away. The hub forwards each prompt under a prompt id of its own, which
//! the agent's machine queues it under and its `user_message` item carries. The hub then
//! follows the agent's journal as it replicates: the turn a forwarded prompt starts, found by
//! that id, answers in its thread, and a turn a note starts says what the agent tells its
//! person on its own, in the thread the work was started from: the thread whose prompt was
//! running when the agent put the work's session in its ledger or spawned it as a helper; else
//! the thread its person wrote in last. A note the agent answers with only [`QUIET`] posts
//! nothing. The hub keeps each work's thread and each person's last thread in its database, so
//! they hold across its restarts; prompts not answered yet are kept in its memory only.
//!
//! A question the agent asks its person goes to the thread its turn answers in, with its
//! choices; the next prompt from that thread while it is open is forwarded as its answer
//! (`question_id`), and once the agent's machine took it as one, the turn answers in that
//! thread. A Stop pressed in a bot's thread ([`PersonalAgents::stop`]) goes to the agent's
//! machine the same way as a prompt, and stops the agent's running turn.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use herder_protocol::{
    AgentMessage, AgentPost, AgentPrompt, AgentPromptOutcome, AgentPromptResult, AgentStop,
    EventBody, HostId, HubMessage, ItemBody, JournalRecord, LedgerEntry, LedgerSession,
    LedgerStatus, PermissionMode, PersonId, PersonalAgentStart, PersonalFact, PlacedSessionOutcome,
    PlacedSessionResult, PlacementId, PromptId, QuestionId, Route, RunState, Schedule, ScheduleRun,
    SessionId, SessionMessage, SessionMessageOutcome, SessionMessageRefusal, SessionMessageResult,
    SessionStatus, SessionSummary, ThreadLink, UserId,
};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::schedules::{Carries, Machines, OFFER_TIMEOUT, Schedules, Work};
use super::store::agent_chats::AgentNote;
use super::{HubStore, blocking};
use crate::auth::Auth;

/// How often each person's agent is looked at besides when something changed.
const TICK: Duration = Duration::from_secs(1);

/// How long an agent's machine may be disconnected before the agent is placed again elsewhere.
pub const GRACE: Duration = Duration::from_secs(5 * 60);

/// How long a host that refused an agent, or did not answer, is passed over for it.
const PASSED_FOR: Duration = Duration::from_secs(60);

/// Tokens of the old conversation a moved agent is seeded with.
const RECENT_TOKENS: usize = 8_000;

/// Events of the old conversation read to seed a moved agent.
const RECENT_EVENTS: usize = 2_000;

/// Characters of a session's message a note quotes.
const QUOTED: usize = 1_500;

/// The first of the ids the hub numbers its notes with; the ids it forwards messages under
/// count up from 1, so the two never meet.
const FIRST_NOTE: u64 = 1 << 48;

/// What an agent answers a note with when its person need hear nothing of it: its chats get
/// nothing.
pub(crate) const QUIET: &str = "(quiet)";

/// Why no personal agent runs while the integration is off.
pub(crate) const OFF: &str = "the personal agent is off on this hub: an owner turns it on in \
                              the herder app, under Integrations";

/// How long the hub waits for an agent's machine to take a prompt from a chat.
const PROMPT_TTL: Duration = Duration::from_secs(120);

/// The hub's personal agents: where each person's runs, and the notes it is sent.
pub(crate) struct PersonalAgents {
    schedules: Arc<Schedules>,
    auth: Arc<Auth>,
    store: Arc<Mutex<HubStore>>,
    grace: Mutex<Duration>,
    wake: Notify,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Whether the agents in the index were read.
    loaded: bool,
    /// Whether the Personal agent integration is on, as kept in the store.
    enabled: bool,
    agents: HashMap<PersonId, Agent>,
    /// What the hub follows of each session it sends notes about.
    turns: HashMap<SessionId, Turn>,
    /// The id of the last note sent.
    last_note: u64,
    /// Notes sent to an agent's machine and not answered yet, by the hub's id: kept in the
    /// database until it took them.
    notes: HashMap<u64, SentNote>,
    /// What the hub follows of the agents' chats.
    chats: Chats,
    /// Prompts from chats forwarded to an agent's machine and not answered yet, by the hub's
    /// id.
    forwarded: HashMap<u64, Forwarded>,
    /// The hub's id of the last prompt forwarded.
    last_prompt: u64,
}

/// A note sent to an agent's machine.
struct SentNote {
    host: HostId,
    person: PersonId,
    message_id: String,
}

/// A chat's thread, and the machine whose bot holds it.
#[derive(Clone, Debug, PartialEq)]
struct Thread {
    host: HostId,
    link: ThreadLink,
}

impl Thread {
    /// Whether `other` is the same thread, whatever link to it the bot gave each time.
    fn is(&self, other: &Thread) -> bool {
        let (a, b) = (&self.link, &other.link);
        self.host == other.host
            && a.kind == b.kind
            && a.bot_id == b.bot_id
            && a.channel_id == b.channel_id
            && a.thread_id == b.thread_id
    }
}

/// What the hub follows of the agents' chats.
#[derive(Default)]
struct Chats {
    /// Each agent's turns, by its session.
    agents: HashMap<SessionId, Chat>,
    /// The thread each piece of work was started from, by its session.
    work: HashMap<SessionId, Thread>,
    /// The thread each person wrote in last.
    last_thread: HashMap<PersonId, Thread>,
}

/// What the hub follows of an agent's conversation, for its chats.
#[derive(Default)]
struct Chat {
    /// Prompts forwarded from chats that have not started a turn yet, with their threads, by
    /// the prompt id their `user_message` item will carry.
    sent: HashMap<String, Thread>,
    /// What started the current turn.
    source: Source,
    /// The current turn's latest message.
    message: Option<String>,
    /// The question the agent asked its person that is open, and the thread it went to.
    question: Option<(QuestionId, Thread)>,
}

/// What started an agent's turn.
#[derive(Clone, Default)]
enum Source {
    /// Its person, in an app.
    #[default]
    Person,
    /// Its person, in a chat's thread.
    Thread(Thread),
    /// A note from herder about this session.
    Note(SessionId),
}

/// A prompt the hub forwarded to an agent's machine.
struct Forwarded {
    /// The machine it went to, the one whose result the hub takes.
    to: HostId,
    /// The bot's machine, and its own id of the prompt.
    from: HostId,
    request_id: u64,
    /// The agent's session.
    session: SessionId,
    /// The id the prompt waits there under to start a turn, and the thread it came from; none
    /// for a stop.
    prompt: Option<(PromptId, Thread)>,
    sent: Instant,
}

struct Agent {
    /// Where it runs.
    current: Option<LedgerSession>,
    /// The agent before, whose conversation the next one carries on from.
    previous: Option<LedgerSession>,
    /// Since when `current`'s machine is disconnected.
    gone_since: Option<Instant>,
    /// The request out to a host.
    starting: Option<Starting>,
    /// The hosts passed over, each until when.
    passed: HashMap<HostId, Instant>,
    /// Why none runs.
    waiting: Option<String>,
    /// Whether the notes kept for it are to be sent once it runs on a connected machine: when
    /// the hub starts, when its machine comes back, and when it starts on another.
    resend: bool,
}

impl Default for Agent {
    fn default() -> Self {
        Self {
            current: None,
            previous: None,
            gone_since: None,
            starting: None,
            passed: HashMap::new(),
            waiting: None,
            resend: true,
        }
    }
}

struct Starting {
    placement_id: PlacementId,
    host: HostId,
    answer_by: Instant,
}

/// What the hub follows of a session's current turn, for its report.
#[derive(Default)]
struct Turn {
    /// The turn's latest message.
    message: Option<String>,
    /// The relay depth of the prompt that started it.
    hops: u32,
}

impl PersonalAgents {
    pub(crate) fn new(
        schedules: Arc<Schedules>,
        auth: Arc<Auth>,
        store: Arc<Mutex<HubStore>>,
    ) -> Self {
        let enabled = store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .personal_agent_enabled()
            .unwrap_or_else(|err| {
                warn!("cannot read the Personal agent integration, so it is off: {err:#}");
                false
            });
        Self {
            schedules,
            auth,
            store,
            grace: Mutex::new(GRACE),
            wake: Notify::new(),
            state: Mutex::new(State {
                enabled,
                ..State::default()
            }),
        }
    }

    /// Turns the Personal agent integration on or off, as an owner just did in the store.
    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.lock().enabled = enabled;
        info!(enabled, "an owner changed the Personal agent integration");
        self.wake.notify_one();
    }

    /// Whether the Personal agent integration is on.
    pub(crate) fn enabled(&self) -> bool {
        self.lock().enabled
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is a few field writes, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets how long an agent's machine may be gone before the agent moves; [`GRACE`] unless
    /// set.
    pub(crate) fn set_grace(&self, grace: Duration) {
        *self.grace.lock().unwrap_or_else(PoisonError::into_inner) = grace;
    }

    fn grace(&self) -> Duration {
        *self.grace.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps every person's agent running until `shutdown`, and tells each its person's
    /// scheduled runs as they end.
    pub(crate) async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let (ended, mut runs) = mpsc::unbounded_channel();
        self.schedules.on_run_end(ended);
        loop {
            if let Err(err) = self.turn().await {
                warn!("cannot look after the personal agents: {err:#}");
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(TICK) => {}
                Some((job, run)) = runs.recv() => {
                    if let Err(err) = self.run_ended(&job, &run).await {
                        warn!(schedule_id = %job.schedule_id, "cannot tell a personal agent about a run: {err:#}");
                    }
                }
            }
        }
    }

    /// One look at every person's agent: start those that have none, move those whose machine
    /// is gone, and give up on starts no host answered.
    async fn turn(&self) -> anyhow::Result<()> {
        if !self.lock().loaded {
            let (found, threads) = blocking(&self.store, |store| {
                Ok((store.index()?, store.agent_threads()?))
            })
            .await?;
            let mut state = self.lock();
            // What the hub learned since it started is newer than what it kept.
            for (_, work, host, link) in threads.work {
                state
                    .chats
                    .work
                    .entry(work)
                    .or_insert(Thread { host, link });
            }
            for (person, host, link) in threads.last {
                state
                    .chats
                    .last_thread
                    .entry(person)
                    .or_insert(Thread { host, link });
            }
            for (host, summary) in found {
                if let Some(person) = live_agent(&summary) {
                    let agent = state.agents.entry(person).or_default();
                    let newer = agent
                        .current
                        .as_ref()
                        .is_none_or(|current| current.session_id < summary.session_id);
                    if newer {
                        agent.current = Some(LedgerSession {
                            session_id: summary.session_id,
                            host_id: host,
                        });
                    }
                }
            }
            state.loaded = true;
        }
        if !self.enabled() {
            return Ok(());
        }
        let now = Instant::now();
        let grace = self.grace();
        let people: Vec<PersonId> = self
            .auth
            .people()
            .into_iter()
            .map(|person| person.person_id)
            .collect();
        for person in people {
            let current = {
                let mut state = self.lock();
                let agent = state.agents.entry(person.clone()).or_default();
                agent.passed.retain(|_, until| *until > now);
                if let Some(starting) = &agent.starting {
                    if starting.answer_by > now {
                        continue;
                    }
                    info!(%person, host_id = %starting.host, "a host did not start a personal agent");
                    let host = starting.host.clone();
                    agent.passed.insert(host, now + PASSED_FOR);
                    agent.starting = None;
                }
                agent.current.clone()
            };
            if let Some(current) = current {
                let (host, session) = (current.host_id.clone(), current.session_id.clone());
                let summary =
                    blocking(&self.store, move |store| store.summary(&host, &session)).await?;
                let archived = summary.as_ref().is_some_and(|summary| {
                    matches!(
                        summary.status,
                        SessionStatus::Archived | SessionStatus::Moved
                    )
                });
                let connected = self.schedules.connected(&current.host_id);
                // Whether the agent runs on, and is to be sent the notes kept for it.
                let runs = {
                    let mut state = self.lock();
                    let agent = state.agents.entry(person.clone()).or_default();
                    if archived {
                        info!(%person, session_id = %current.session_id, "a personal agent was archived; starting another");
                        agent.current = None;
                        agent.previous = None;
                        None
                    } else if connected {
                        let back = agent.gone_since.take().is_some();
                        agent.waiting = None;
                        Some(std::mem::take(&mut agent.resend) || back)
                    } else {
                        let since = *agent.gone_since.get_or_insert(now);
                        if now.duration_since(since) < grace {
                            continue;
                        }
                        info!(%person, host_id = %current.host_id, "a personal agent's machine is gone; moving the agent");
                        agent.previous = agent.current.take();
                        agent.gone_since = None;
                        None
                    }
                };
                match runs {
                    Some(true) => {
                        self.resend(&person, &current).await?;
                        continue;
                    }
                    Some(false) => continue,
                    None => {}
                }
            }
            self.place(&person, now).await?;
        }
        Ok(())
    }

    /// Sends `person`'s agent to the host the placement picks, or notes why none fits.
    async fn place(&self, person: &PersonId, now: Instant) -> anyhow::Result<()> {
        let (passed, previous) = {
            let mut state = self.lock();
            let agent = state.agents.entry(person.clone()).or_default();
            let passed = agent.passed.keys().cloned().collect();
            (passed, agent.previous.clone())
        };
        let work = Work {
            project_id: None,
            provider: None,
            needs: &[],
            person: Some(person),
            carries: Carries::default(),
        };
        let host = match self.schedules.place_for(Machines::AlwaysOn, work, &passed) {
            Ok(host) => host,
            Err((_, message)) => {
                let mut state = self.lock();
                state.agents.entry(person.clone()).or_default().waiting = Some(message);
                return Ok(());
            }
        };
        let user = UserId::new(person.as_str());
        let prompt = blocking(&self.store, move |store| {
            seed(store, &user, previous.as_ref())
        })
        .await?;
        let placement_id = PlacementId::new(ulid::Ulid::generate().to_string());
        let start = PersonalAgentStart {
            placement_id: placement_id.clone(),
            person_id: person.clone(),
            prompt,
        };
        if !self
            .schedules
            .send_to(&host, HubMessage::StartPersonalAgent(start))
        {
            return Ok(());
        }
        info!(%person, host_id = %host, %placement_id, "starting a personal agent");
        let mut state = self.lock();
        let agent = state.agents.entry(person.clone()).or_default();
        agent.starting = Some(Starting {
            placement_id,
            host,
            answer_by: now + OFFER_TIMEOUT,
        });
        agent.waiting = None;
        Ok(())
    }

    /// Takes `host`'s answer to an agent it was sent; false when `result` is not about one.
    pub(crate) fn started(&self, host: &HostId, result: &PlacedSessionResult) -> bool {
        let mut state = self.lock();
        let Some((person, agent)) = state.agents.iter_mut().find(|(_, agent)| {
            agent.starting.as_ref().is_some_and(|starting| {
                starting.placement_id == result.placement_id && starting.host == *host
            })
        }) else {
            return false;
        };
        agent.starting = None;
        match &result.outcome {
            PlacedSessionOutcome::Started { session_id } => {
                info!(%person, host_id = %host, %session_id, "personal agent started");
                agent.current = Some(LedgerSession {
                    session_id: session_id.clone(),
                    host_id: host.clone(),
                });
                agent.previous = None;
                agent.waiting = None;
                agent.resend = true;
            }
            PlacedSessionOutcome::Refused { message } => {
                info!(%person, host_id = %host, %message, "a host refused a personal agent");
                agent
                    .passed
                    .insert(host.clone(), Instant::now() + PASSED_FOR);
                agent.waiting = Some(message.clone());
            }
        }
        drop(state);
        self.wake.notify_one();
        true
    }

    /// Where `person`'s agent runs, and why none does.
    pub(crate) fn agent_of(&self, person: &PersonId) -> (Option<LedgerSession>, Option<String>) {
        let state = self.lock();
        let off = (!state.enabled).then(|| OFF.to_owned());
        let Some(agent) = state.agents.get(person) else {
            return (None, off);
        };
        let waiting = off
            .or_else(|| agent.waiting.clone())
            .filter(|_| agent.current.is_none() && agent.starting.is_none());
        (agent.current.clone(), waiting)
    }

    /// The person whose agent `session` is, of the agents running now.
    fn person_of_agent(&self, session: &SessionId) -> Option<(PersonId, LedgerSession)> {
        self.lock().agents.iter().find_map(|(person, agent)| {
            let current = agent.current.as_ref()?;
            (current.session_id == *session).then(|| (person.clone(), current.clone()))
        })
    }

    /// Takes `events` of `host`'s `session`, new to the hub, and sends the notes they make to
    /// the agents that watch it. Not awaited: the batch's ack does not wait on it.
    pub(crate) fn stored(
        self: &Arc<Self>,
        host: &HostId,
        session: &SessionId,
        events: &[JournalRecord],
    ) {
        if events.is_empty() {
            return;
        }
        if let Some((person, _)) = self.person_of_agent(session) {
            self.agent_said(&person, session, events);
            return;
        }
        let (agents, host, session, events) = (
            Arc::clone(self),
            host.clone(),
            session.clone(),
            events.to_vec(),
        );
        tokio::spawn(async move {
            if let Err(err) = agents.note(&host, &session, events).await {
                warn!(%session, "cannot tell a personal agent about a session: {err:#}");
            }
        });
    }

    async fn note(
        &self,
        host: &HostId,
        session: &SessionId,
        events: Vec<JournalRecord>,
    ) -> anyhow::Result<()> {
        let (owner, id) = (host.clone(), session.clone());
        let (summary, watchers) = blocking(&self.store, move |store| {
            Ok((store.summary(&owner, &id)?, store.ledger_watchers(&id)?))
        })
        .await?;
        let Some(summary) = summary else {
            return Ok(());
        };
        // Its person's ledger names it, or it is the agent's helper. An agent that is not
        // running now gets its notes once it does.
        let mut watching: Vec<(PersonId, bool)> = watchers
            .into_iter()
            .map(|person| (PersonId::new(person.as_str()), false))
            .collect();
        if let Some(parent) = &summary.parent
            && let Some((person, agent)) = self.person_of_agent(parent)
            && !watching.iter().any(|(watcher, _)| *watcher == person)
        {
            self.started_work(&person, &agent.session_id, session).await;
            watching.push((person, true));
        }
        if watching.is_empty() {
            return Ok(());
        }
        for record in events {
            let body = record.body.decode();
            // A session's first prompt opens its work, so it is not its person talking to it.
            let opening = match direct(&record, &body) {
                true => {
                    let (owner, id, seq) = (host.clone(), session.clone(), record.seq);
                    !blocking(&self.store, move |store| {
                        prompted_before(store, &owner, &id, seq)
                    })
                    .await?
                }
                false => false,
            };
            let text = {
                let mut state = self.lock();
                let turn = state.turns.entry(session.clone()).or_default();
                follow(turn, &body);
                watching
                    .iter()
                    .map(|(person, helper)| {
                        let wrote = !opening
                            && record
                                .by
                                .as_ref()
                                .is_some_and(|by| by.as_str() == person.as_str());
                        note_text(&summary, host, &body, turn, wrote, *helper)
                    })
                    .collect::<Vec<_>>()
            };
            for ((person, _), text) in watching.iter().zip(text) {
                let Some(text) = text else { continue };
                let hops = self.lock().turns.get(session).map_or(0, |turn| turn.hops);
                let message = AgentMessage {
                    sender_session_id: session.clone(),
                    message_id: format!("herder-note:{session}:{}", record.seq),
                    hop_count: hops + 1,
                    permission_ceiling: PermissionMode::FullAccess,
                };
                self.send(person, AgentNote { text, message }).await?;
            }
        }
        Ok(())
    }

    /// Tells the agent of the person who created `job` that `run` ended.
    async fn run_ended(&self, job: &Schedule, run: &ScheduleRun) -> anyhow::Result<()> {
        let person = PersonId::new(job.created_by.as_str());
        let state = match run.state {
            RunState::Done => "finished",
            RunState::Failed => "failed",
            RunState::Missed => "was missed",
            _ => return Ok(()),
        };
        let mut text = format!(
            "[herder] A run of the scheduled job \"{}\" ({}) {state}",
            job.spec.name, job.schedule_id
        );
        if let (Some(session), Some(host)) = (&run.session_id, &run.host_id) {
            text.push_str(&format!(" in session {session} on {host}"));
        }
        if let Some(message) = &run.message {
            text.push_str(&format!(": {}", quote(message)));
        }
        text.push_str(
            ". Look at its session if the person should hear about it; otherwise note it in \
             the ledger quietly.",
        );
        // A run without a session is from the agent itself, as the note needs a sender.
        let Some(sender) = run
            .session_id
            .clone()
            .or_else(|| self.agent_of(&person).0.map(|agent| agent.session_id))
        else {
            return Ok(());
        };
        let message = AgentMessage {
            sender_session_id: sender,
            message_id: format!("herder-run:{}", run.run_id),
            hop_count: 1,
            permission_ceiling: PermissionMode::FullAccess,
        };
        self.send(&person, AgentNote { text, message }).await
    }

    /// Keeps `note` for `person`'s agent and sends it there when its machine is connected;
    /// otherwise it goes once the agent runs on a connected machine.
    async fn send(&self, person: &PersonId, note: AgentNote) -> anyhow::Result<()> {
        let (owner, kept) = (person.clone(), note.clone());
        blocking(&self.store, move |store| {
            store.put_agent_note(&owner, &kept)
        })
        .await?;
        match self.agent_of(person).0 {
            Some(agent) if self.schedules.connected(&agent.host_id) => {
                self.deliver(person, &agent, note);
            }
            _ => info!(%person, "a personal agent is away; a note waits for it"),
        }
        Ok(())
    }

    /// Sends every note kept for `person`'s agent to it at `agent`.
    async fn resend(&self, person: &PersonId, agent: &LedgerSession) -> anyhow::Result<()> {
        let owner = person.clone();
        let notes = blocking(&self.store, move |store| store.agent_notes(&owner)).await?;
        // Those sent before and not answered are sent again; the agent's machine takes each
        // message id once.
        self.lock().notes.retain(|_, sent| sent.person != *person);
        if !notes.is_empty() {
            info!(%person, notes = notes.len(), "sending a personal agent the notes kept for it");
        }
        for note in notes {
            self.deliver(person, agent, note);
        }
        Ok(())
    }

    /// Sends `note` to `person`'s agent at `agent`, and follows it until its machine answers.
    fn deliver(&self, person: &PersonId, agent: &LedgerSession, note: AgentNote) {
        let request_id = {
            let mut state = self.lock();
            state.last_note = state.last_note.max(FIRST_NOTE) + 1;
            let request_id = state.last_note;
            state.notes.insert(
                request_id,
                SentNote {
                    host: agent.host_id.clone(),
                    person: person.clone(),
                    message_id: note.message.message_id.clone(),
                },
            );
            request_id
        };
        let sent = self.schedules.send_to(
            &agent.host_id,
            HubMessage::SessionMessage(SessionMessage {
                request_id,
                person: person.clone(),
                session_id: agent.session_id.clone(),
                text: note.text,
                message: note.message,
            }),
        );
        if !sent {
            // Kept: it goes when the machine is back or the agent moves.
            self.lock().notes.remove(&request_id);
        }
    }

    /// Takes `host`'s answer to a note; false when `result` is not about one. A note taken,
    /// or one its machine never will take, is no longer kept; any other waits for the next
    /// time the notes are sent.
    pub(crate) fn note_result(&self, host: &HostId, result: &SessionMessageResult) -> bool {
        let sent = {
            let mut state = self.lock();
            let ours = state
                .notes
                .get(&result.request_id)
                .is_some_and(|sent| sent.host == *host);
            if !ours {
                return false;
            }
            state.notes.remove(&result.request_id)
        };
        let Some(sent) = sent else { return true };
        let done = match &result.outcome {
            SessionMessageOutcome::Delivered { .. } => true,
            SessionMessageOutcome::Refused { reason, message } => {
                info!(person = %sent.person, %message, "an agent's machine did not take a note");
                *reason == SessionMessageRefusal::NotAllowed
            }
        };
        if done {
            let store = Arc::clone(&self.store);
            tokio::spawn(async move {
                let (person, message_id) = (sent.person, sent.message_id);
                if let Err(err) = blocking(&store, move |store| {
                    store.delete_agent_note(&person, &message_id)
                })
                .await
                {
                    warn!("cannot forget a note an agent took: {err:#}");
                }
            });
        }
        true
    }
}

impl PersonalAgents {
    /// The agent of `person`, who wrote to or pressed Stop in one of `host`'s bots; else why
    /// none takes it, for the person.
    fn reach(&self, host: &HostId, person: &PersonId) -> Result<LedgerSession, String> {
        if !self.schedules.owned_host(host) {
            return Err(
                "This bot's machine is not one of its hub owners' machines, so the hub \
                 takes no messages from its bots."
                    .to_owned(),
            );
        }
        if self.auth.role(&UserId::new(person.as_str())).is_none() {
            return Err(
                "You are not on this bot's hub, so you have no personal agent: an owner \
                 invites you in the herder app."
                    .to_owned(),
            );
        }
        if !self.enabled() {
            return Err(format!("Your personal agent does not run: {OFF}."));
        }
        let (agent, waiting) = self.agent_of(person);
        let Some(agent) = agent else {
            return Err(match waiting {
                Some(waiting) => format!("Your personal agent is waiting: {waiting}."),
                None => "Your personal agent is starting: try again in a moment.".to_owned(),
            });
        };
        if !self.schedules.connected(&agent.host_id) {
            return Err(
                "Your personal agent's machine is away: the hub starts your agent on \
                 another one in a few minutes. Try again then."
                    .to_owned(),
            );
        }
        Ok(agent)
    }

    /// Notes a prompt from a thread, or a stop, forwarded from `from` to `agent`'s machine; the
    /// hub's id of it.
    fn forward(
        &self,
        agent: &LedgerSession,
        from: &HostId,
        request_id: u64,
        prompt: Option<(PromptId, Thread)>,
    ) -> u64 {
        let mut state = self.lock();
        state
            .forwarded
            .retain(|_, forwarded| forwarded.sent.elapsed() < PROMPT_TTL);
        state.last_prompt += 1;
        let id = state.last_prompt;
        if let Some((prompt_id, thread)) = &prompt {
            let chat = state
                .chats
                .agents
                .entry(agent.session_id.clone())
                .or_default();
            chat.sent
                .insert(prompt_id.as_str().to_owned(), thread.clone());
        }
        state.forwarded.insert(
            id,
            Forwarded {
                to: agent.host_id.clone(),
                from: from.clone(),
                request_id,
                session: agent.session_id.clone(),
                prompt,
                sent: Instant::now(),
            },
        );
        id
    }

    /// Takes `prompt`, a person's message to one of `host`'s bots, for their agent: forwards it
    /// to the agent's machine, as the answer to the question the agent asked in its thread if
    /// one is open, or answers why no agent takes it.
    pub(crate) fn prompt(&self, host: &HostId, prompt: AgentPrompt) -> Option<HubMessage> {
        let request_id = prompt.request_id;
        let agent = match self.reach(host, &prompt.person) {
            Ok(agent) => agent,
            Err(message) => return Some(refused(request_id, message)),
        };
        let thread = Thread {
            host: host.clone(),
            link: prompt.thread.clone(),
        };
        let question_id = self
            .lock()
            .chats
            .agents
            .get(&agent.session_id)
            .and_then(|chat| chat.question.as_ref())
            .filter(|(_, asked_in)| asked_in.is(&thread))
            .map(|(question_id, _)| question_id.clone());
        let prompt_id = PromptId::new(ulid::Ulid::generate().to_string());
        let id = self.forward(&agent, host, request_id, Some((prompt_id.clone(), thread)));
        let forwarded = AgentPrompt {
            request_id: id,
            session_id: Some(agent.session_id.clone()),
            prompt_id: Some(prompt_id),
            question_id,
            ..prompt
        };
        if self
            .schedules
            .send_to(&agent.host_id, HubMessage::AgentPrompt(forwarded))
        {
            return None;
        }
        self.unsent(id);
        Some(refused(
            request_id,
            "Your personal agent's machine just went away: try again in a few minutes.".into(),
        ))
    }

    /// Takes `stop`, a person's press of Stop in a thread of one of `host`'s bots: forwards it
    /// to their agent's machine, which stops the agent's running turn, or answers why no agent
    /// takes it.
    pub(crate) fn stop(&self, host: &HostId, stop: AgentStop) -> Option<HubMessage> {
        let request_id = stop.request_id;
        let agent = match self.reach(host, &stop.person) {
            Ok(agent) => agent,
            Err(message) => return Some(refused(request_id, message)),
        };
        let id = self.forward(&agent, host, request_id, None);
        let forwarded = AgentStop {
            request_id: id,
            session_id: Some(agent.session_id.clone()),
            ..stop
        };
        if self
            .schedules
            .send_to(&agent.host_id, HubMessage::AgentStop(forwarded))
        {
            return None;
        }
        self.unsent(id);
        Some(refused(
            request_id,
            "Your personal agent's machine just went away: try again in a few minutes.".into(),
        ))
    }

    /// Takes the answer of `host`, an agent's machine, to a prompt or stop the hub forwarded,
    /// and sends it on to the bot's machine. A prompt that answered the agent's question starts
    /// no turn: the running turn answers in its thread instead.
    pub(crate) fn prompted(&self, host: &HostId, mut result: AgentPromptResult) {
        let from_target = self
            .lock()
            .forwarded
            .get(&result.request_id)
            .is_some_and(|forwarded| forwarded.to == *host);
        if !from_target {
            return;
        }
        let forwarded = match &result.outcome {
            AgentPromptOutcome::Refused { .. } => self.unsent(result.request_id),
            AgentPromptOutcome::Delivered { answered: true, .. } => {
                let forwarded = self.unsent(result.request_id);
                if let Some(Forwarded {
                    session,
                    prompt: Some((_, thread)),
                    ..
                }) = &forwarded
                {
                    self.lock().chats.answered(session, thread);
                }
                forwarded
            }
            AgentPromptOutcome::Delivered { .. } => {
                self.lock().forwarded.remove(&result.request_id)
            }
        };
        let Some(forwarded) = forwarded else { return };
        result.request_id = forwarded.request_id;
        // A bot's machine that went away gave up on it.
        self.schedules
            .send_to(&forwarded.from, HubMessage::AgentPromptResult(result));
    }

    /// Forgets the forwarded prompt or stop `id`, which no turn will start.
    fn unsent(&self, id: u64) -> Option<Forwarded> {
        let mut state = self.lock();
        let forwarded = state.forwarded.remove(&id)?;
        if let Some((prompt_id, _)) = &forwarded.prompt
            && let Some(chat) = state.chats.agents.get_mut(&forwarded.session)
        {
            chat.sent.remove(prompt_id.as_str());
        }
        Some(forwarded)
    }

    /// Notes that `person`'s agent put `session` in its ledger: work started from the thread
    /// whose prompt runs now, unless it was started from one before.
    pub(crate) async fn ledger_put(&self, person: &PersonId, session: &SessionId) {
        if let Some(agent) = self.agent_of(person).0 {
            self.started_work(person, &agent.session_id, session).await;
        }
    }

    /// Notes that `person`'s agent `agent` started `work` now: from the thread whose prompt
    /// runs, if one does and the work has no thread yet. Kept in the database too.
    async fn started_work(&self, person: &PersonId, agent: &SessionId, work: &SessionId) {
        let Some(thread) = self.lock().chats.started_work(agent, work) else {
            return;
        };
        let (person, work) = (person.clone(), work.clone());
        let kept = blocking(&self.store, move |store| {
            store.put_work_thread(&person, &work, &thread.host, &thread.link)
        })
        .await;
        if let Err(err) = kept {
            warn!("cannot keep the thread work was started from: {err:#}");
        }
    }

    /// Follows `events` of `person`'s agent `session`, and posts what its turns end with to
    /// the chats they concern.
    fn agent_said(&self, person: &PersonId, session: &SessionId, events: &[JournalRecord]) {
        let (posts, last): (Vec<_>, _) = {
            let mut state = self.lock();
            let before = state.chats.last_thread.get(person).cloned();
            let posts = events
                .iter()
                .filter_map(|record| state.chats.follow(person, session, record.body.decode()))
                .collect();
            let last = state.chats.last_thread.get(person).cloned();
            (posts, last.filter(|last| before.as_ref() != Some(last)))
        };
        if let Some(thread) = last {
            let (store, person) = (Arc::clone(&self.store), person.clone());
            tokio::spawn(async move {
                let kept = blocking(&store, move |store| {
                    store.set_last_thread(&person, &thread.host, &thread.link)
                })
                .await;
                if let Err(err) = kept {
                    warn!("cannot keep the thread a person wrote in last: {err:#}");
                }
            });
        }
        for (thread, text, reply) in posts {
            let post = AgentPost {
                person: person.clone(),
                thread: thread.link,
                text,
                reply,
            };
            if !self
                .schedules
                .send_to(&thread.host, HubMessage::AgentPost(post))
            {
                info!(%person, host_id = %thread.host, "a bot's machine is away; a personal agent's post was dropped");
            }
        }
    }
}

impl Chats {
    /// Notes that a prompt from `thread` answered the question the agent `agent` asked: its
    /// running turn answers there, as one the thread started.
    fn answered(&mut self, agent: &SessionId, thread: &Thread) {
        let Some(chat) = self.agents.get_mut(agent) else {
            return;
        };
        chat.question = None;
        chat.source = Source::Thread(thread.clone());
    }

    /// Notes that the agent `agent` started `work` now: from the thread whose prompt runs, if
    /// one does and the work has no thread yet. The thread it notes, if any.
    fn started_work(&mut self, agent: &SessionId, work: &SessionId) -> Option<Thread> {
        if self.work.contains_key(work) {
            return None;
        }
        let Some(Chat {
            source: Source::Thread(thread),
            ..
        }) = self.agents.get(agent)
        else {
            return None;
        };
        self.work.insert(work.clone(), thread.clone());
        Some(thread.clone())
    }

    /// Follows `body`, of `person`'s agent `session`: what it posts in a chat, if anything,
    /// with the thread, and whether it answers a prompt from there.
    fn follow(
        &mut self,
        person: &PersonId,
        session: &SessionId,
        body: EventBody,
    ) -> Option<(Thread, String, bool)> {
        let chat = self.agents.entry(session.clone()).or_default();
        match body {
            EventBody::ItemAdded { item } if item.parent_call_id.is_none() => match item.body {
                ItemBody::UserMessage { .. } => {
                    chat.message = None;
                    chat.source = match item.agent_message {
                        Some(message) => Source::Note(message.sender_session_id),
                        None => match chat.sent.remove(item.id.as_str()) {
                            Some(thread) => {
                                self.last_thread.insert(person.clone(), thread.clone());
                                Source::Thread(thread)
                            }
                            None => Source::Person,
                        },
                    };
                    None
                }
                ItemBody::AssistantMessage { text } => {
                    chat.message = Some(text);
                    None
                }
                _ => None,
            },
            EventBody::QuestionAsked {
                question_id,
                text,
                choices,
                ..
            } => {
                let (thread, reply) = match &chat.source {
                    Source::Thread(thread) => (thread, true),
                    Source::Note(about) => (
                        self.work
                            .get(about)
                            .or_else(|| self.last_thread.get(person))?,
                        false,
                    ),
                    Source::Person => return None,
                };
                chat.question = Some((question_id, thread.clone()));
                Some((thread.clone(), question_text(&text, &choices), reply))
            }
            EventBody::QuestionAnswered { question_id, .. } => {
                if chat
                    .question
                    .as_ref()
                    .is_some_and(|(open, _)| *open == question_id)
                {
                    chat.question = None;
                }
                None
            }
            EventBody::TurnCompleted { .. } => {
                chat.question = None;
                let message = chat.message.take();
                match std::mem::take(&mut chat.source) {
                    Source::Thread(thread) => {
                        Some((thread, message.unwrap_or_else(|| "Done.".into()), true))
                    }
                    Source::Note(about) => {
                        let thread = self
                            .work
                            .get(&about)
                            .or_else(|| self.last_thread.get(person))?;
                        let message = message.filter(|message| message.trim() != QUIET)?;
                        Some((thread.clone(), message, false))
                    }
                    Source::Person => None,
                }
            }
            EventBody::TurnFailed { error, .. } => {
                chat.message = None;
                chat.question = None;
                let Source::Thread(thread) = std::mem::take(&mut chat.source) else {
                    return None;
                };
                let text = format!(
                    "Your personal agent stopped on an error: {}",
                    quote(&error.message)
                );
                Some((thread, text, true))
            }
            EventBody::TurnInterrupted { .. } => {
                chat.message = None;
                chat.question = None;
                let Source::Thread(thread) = std::mem::take(&mut chat.source) else {
                    return None;
                };
                Some((thread, "Stopped.".into(), true))
            }
            _ => None,
        }
    }
}

/// A question the agent asks its person, as a chat shows it: with its choices, and how to
/// answer.
fn question_text(text: &str, choices: &[String]) -> String {
    let mut out = text.trim().to_owned();
    if !choices.is_empty() {
        out.push('\n');
        for choice in choices {
            out.push_str(&format!("\n• {choice}"));
        }
    }
    out.push_str("\n\nReply here to answer.");
    out
}

/// The hub's answer that no agent took the prompt or stop `request_id`, with why.
fn refused(request_id: u64, message: String) -> HubMessage {
    HubMessage::AgentPromptResult(AgentPromptResult {
        request_id,
        outcome: AgentPromptOutcome::Refused { message },
    })
}

/// The person whose live agent `summary` is: marked as theirs, and neither archived nor moved.
fn live_agent(summary: &SessionSummary) -> Option<PersonId> {
    let live = !matches!(
        summary.status,
        SessionStatus::Archived | SessionStatus::Moved
    );
    summary.personal_agent.clone().filter(|_| live)
}

/// Whether `record`, of `body`, is a prompt someone wrote, not an agent's message.
fn direct(record: &JournalRecord, body: &EventBody) -> bool {
    record.by.is_some()
        && matches!(body, EventBody::ItemAdded { item }
            if item.parent_call_id.is_none()
                && item.agent_message.is_none()
                && matches!(item.body, ItemBody::UserMessage { .. }))
}

/// Whether `host`'s `session` was prompted before `seq`.
fn prompted_before(
    store: &HubStore,
    host: &HostId,
    session: &SessionId,
    seq: herder_protocol::Seq,
) -> super::store::Result<bool> {
    let before = usize::try_from(seq.saturating_sub(1)).unwrap_or(usize::MAX);
    Ok(store
        .records(host, session, 0, before)?
        .into_iter()
        .any(|record| {
            matches!(record.body.decode(), EventBody::ItemAdded { item }
                if item.parent_call_id.is_none()
                    && matches!(item.body, ItemBody::UserMessage { .. }))
        }))
}

/// Follows a session's turn: its prompt's relay depth and its latest message.
fn follow(turn: &mut Turn, body: &EventBody) {
    match body {
        EventBody::TurnStarted { .. } => turn.message = None,
        EventBody::ItemAdded { item } if item.parent_call_id.is_none() => match &item.body {
            ItemBody::UserMessage { .. } => {
                turn.hops = item
                    .agent_message
                    .as_ref()
                    .map_or(0, |message| message.hop_count);
            }
            ItemBody::AssistantMessage { text } => turn.message = Some(text.clone()),
            _ => {}
        },
        _ => {}
    }
}

/// The note an event of `summary`'s session makes for an agent watching it, if any: `wrote`
/// when the agent's person sent it, `helper` when the session is the agent's own child.
fn note_text(
    summary: &SessionSummary,
    host: &HostId,
    body: &EventBody,
    turn: &Turn,
    wrote: bool,
    helper: bool,
) -> Option<String> {
    let session = &summary.session_id;
    let name = match (&summary.title, &summary.task) {
        (Some(title), _) | (None, Some(title)) => format!(" \"{title}\""),
        (None, None) => String::new(),
    };
    let what = if helper {
        format!("Your helper {session}{name}")
    } else {
        format!("Session {session}{name} on {host}")
    };
    let prs = summary
        .prs
        .iter()
        .map(|pr| format!("{} ({:?})", pr.url, pr.state).to_lowercase())
        .collect::<Vec<_>>();
    let text = match body {
        EventBody::TurnCompleted { .. } => {
            let mut text = format!("[herder] {what} finished a turn");
            if let Some(message) = &turn.message {
                text.push_str(&format!(". Its final message: {}", quote(message)));
            }
            if !prs.is_empty() {
                text.push_str(&format!(". Its pull requests: {}", prs.join(", ")));
            }
            text.push_str(
                ". Update its ledger entry. Tell your person only when the work is done \
                 (merged, deployed), blocked, or needs their decision.",
            );
            text
        }
        EventBody::TurnFailed { error, .. } => format!(
            "[herder] {what} stopped on an error: {}. Retry it, work around it, or tell your \
             person when it blocks the work.",
            quote(&error.message)
        ),
        EventBody::QuestionAsked {
            question_id,
            text,
            choices,
            multi_select,
            routed_to,
            ..
        } => {
            let mut note = format!(
                "[herder] {what} asks (question_id {question_id}): {}",
                quote(text)
            );
            if !choices.is_empty() {
                let listed: Vec<String> = choices
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| format!("{index}. {choice}"))
                    .collect();
                note.push_str(&format!(
                    " Choices{}: {}",
                    if *multi_select {
                        ", several allowed"
                    } else {
                        ""
                    },
                    listed.join("; ")
                ));
            }
            note.push_str(&answer_how(
                helper && *routed_to == Route::Primary,
                "question",
            ));
            note
        }
        EventBody::ApprovalRequested {
            approval_id,
            summary: asked,
            routed_to,
            ..
        } => {
            let mut note = format!(
                "[herder] {what} asks to run (approval_id {approval_id}): {}",
                quote(asked)
            );
            note.push_str(&answer_how(
                helper && *routed_to == Route::Primary,
                "approval",
            ));
            note
        }
        EventBody::ItemAdded { item } if wrote && item.agent_message.is_none() => {
            let ItemBody::UserMessage { text, .. } = &item.body else {
                return None;
            };
            format!(
                "[herder] Your person wrote to {} directly: {}. Update its ledger entry if this \
                 changes the work; do not answer it for them.",
                what.trim_start_matches("Your helper ")
                    .trim_start_matches("Session "),
                quote(text)
            )
        }
        _ => return None,
    };
    Some(text)
}

/// How to answer a question or approval of the session.
fn answer_how(helper: bool, kind: &str) -> String {
    let how = if helper {
        " Answer it with `answer`, or `escalate` it to your person.".to_owned()
    } else {
        format!(
            " Answer it with `command` and `answer_{kind}` for that session, or ask your person \
             and answer it for them."
        )
    };
    format!(
        "{how} Decide yourself how the work is done; ask your person only about what they get: \
         scope, product behaviour, UX trade-offs."
    )
}

/// `text` cut to [`QUOTED`] characters, on one line.
fn quote(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= QUOTED {
        return line;
    }
    let cut: String = line.chars().take(QUOTED).collect();
    format!("{cut}…")
}

/// The first prompt of `person`'s agent: what it is, its ledger and memory, and the recent
/// conversation of `previous`, the agent it carries on from.
fn seed(
    store: &HubStore,
    person: &UserId,
    previous: Option<&LedgerSession>,
) -> super::store::Result<String> {
    let (default_name, prompt) = store.agent_defaults()?;
    let name = store.agent_name(person)?.unwrap_or(default_name);
    let ledger = store.ledger(person)?;
    let facts = store.personal_facts(person)?;
    let recent = match previous {
        Some(previous) => recent(store, previous)?,
        None => Vec::new(),
    };
    Ok(seed_text(
        &name,
        &prompt,
        &ledger,
        &facts,
        &recent,
        previous.is_some(),
    ))
}

/// The recent conversation of the agent `previous`, oldest first, as lines of who said what.
fn recent(store: &HubStore, previous: &LedgerSession) -> super::store::Result<Vec<String>> {
    let held = store.held(&previous.host_id, &previous.session_id)?;
    let from = held.saturating_sub(RECENT_EVENTS as u64);
    let records = store.records(&previous.host_id, &previous.session_id, from, RECENT_EVENTS)?;
    let items: Vec<_> = records
        .into_iter()
        .filter_map(|record| match record.body.decode() {
            EventBody::ItemAdded { item } => Some(item),
            _ => None,
        })
        .collect();
    Ok(crate::handoff::transcript(items, RECENT_TOKENS)
        .into_iter()
        .filter_map(|item| match item.body {
            ItemBody::UserMessage { text, .. } if item.agent_message.is_some() => {
                Some(format!("note: {}", quote(&text)))
            }
            ItemBody::UserMessage { text, .. } => Some(format!("person: {}", quote(&text))),
            ItemBody::AssistantMessage { text } => Some(format!("you: {}", quote(&text))),
            _ => None,
        })
        .collect())
}

fn seed_text(
    name: &str,
    prompt: &str,
    ledger: &[LedgerEntry],
    facts: &[PersonalFact],
    recent: &[String],
    moved: bool,
) -> String {
    let mut text = format!(
        "[herder] You are {name}, your person's personal agent. herder's instructions for \
         this session say how you run their work. "
    );
    text.push_str(if moved {
        "Your machine went away, so you carry on here, on another machine, from your ledger, \
         your memory and your recent conversation below. Nothing needs saying to your person \
         about the move."
    } else {
        "You start now. Reply with one short line: who you are and that you are ready."
    });
    if !prompt.is_empty() {
        text.push_str(&format!("\n\nThe hub's agent prompt:\n{prompt}"));
    }
    text.push_str("\n\nYour ledger:");
    if ledger.is_empty() {
        text.push_str(" empty.");
    }
    for entry in ledger {
        let spec = &entry.spec;
        let status = match spec.status {
            LedgerStatus::Active => "active",
            LedgerStatus::Blocked => "blocked",
            LedgerStatus::Done => "done",
            LedgerStatus::Dropped => "dropped",
        };
        text.push_str(&format!(
            "\n- [{status}] {} ({})",
            spec.goal, entry.entry_id
        ));
        if let Some(session) = &spec.session {
            text.push_str(&format!(
                ", session {} on {}",
                session.session_id, session.host_id
            ));
        }
        for (label, list) in [
            ("decisions", &spec.decisions),
            ("PRs", &spec.prs),
            ("open questions", &spec.open_questions),
        ] {
            if !list.is_empty() {
                text.push_str(&format!("; {label}: {}", list.join(" | ")));
            }
        }
    }
    text.push_str("\n\nWhat you know about your person:");
    if facts.is_empty() {
        text.push_str(" nothing yet.");
    }
    for fact in facts {
        text.push_str(&format!("\n- {} ({})", fact.text, fact.id));
    }
    if !recent.is_empty() {
        text.push_str("\n\nYour recent conversation, condensed:\n");
        text.push_str(&recent.join("\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use herder_protocol::{FactId, LedgerEntryId, LedgerEntrySpec, Timestamp};

    use super::*;

    #[test]
    fn a_moved_agent_is_seeded_with_its_ledger_memory_and_conversation() {
        let entry = LedgerEntry {
            entry_id: LedgerEntryId::new("e1"),
            spec: LedgerEntrySpec {
                goal: "Fix the padding".into(),
                session: Some(LedgerSession {
                    session_id: SessionId::new("s1"),
                    host_id: HostId::new("mac"),
                }),
                status: LedgerStatus::Active,
                decisions: vec!["Use the system inset".into()],
                prs: Vec::new(),
                open_questions: Vec::new(),
            },
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        };
        let fact = PersonalFact {
            id: FactId::new("f1"),
            text: "Prefers squash merges".into(),
            learned_at: Timestamp::now(),
        };
        let text = seed_text(
            "Rex",
            "Answer briefly.",
            &[entry],
            &[fact],
            &["person: how is the padding going?".into()],
            true,
        );
        assert!(text.starts_with("[herder] You are Rex"));
        assert!(text.contains("carry on here"));
        assert!(text.contains("Answer briefly."));
        assert!(text.contains(
            "- [active] Fix the padding (e1), session s1 on mac; decisions: Use the system inset"
        ));
        assert!(text.contains("- Prefers squash merges (f1)"));
        assert!(text.ends_with("person: how is the padding going?"));
        let fresh = seed_text("Collie", "", &[], &[], &[], false);
        assert!(fresh.contains("Your ledger: empty."));
        assert!(fresh.contains("You start now"));
    }

    fn thread(id: &str) -> Thread {
        Thread {
            host: HostId::new("linux"),
            link: herder_protocol::ThreadLink {
                kind: herder_protocol::BotKind::Slack,
                bot_id: herder_protocol::BotId::new("trash-can"),
                channel_id: "C1".into(),
                thread_id: id.into(),
                url: None,
            },
        }
    }

    fn item(id: &str, body: ItemBody, agent_message: Option<AgentMessage>) -> EventBody {
        EventBody::ItemAdded {
            item: herder_protocol::Item {
                agent_message,
                follow_up: None,
                parent_call_id: None,
                id: herder_protocol::ItemId::new(id),
                turn_id: herder_protocol::TurnId::new("t"),
                body,
            },
        }
    }

    /// A prompt queued as `id`, saying `text`.
    fn prompt(id: &str, text: &str) -> EventBody {
        let text = text.into();
        item(
            id,
            ItemBody::UserMessage {
                text,
                attachments: Vec::new(),
            },
            None,
        )
    }

    fn note(about: &str) -> EventBody {
        let message = AgentMessage {
            sender_session_id: SessionId::new(about),
            message_id: format!("herder-note:{about}:1"),
            hop_count: 1,
            permission_ceiling: PermissionMode::FullAccess,
        };
        let body = ItemBody::UserMessage {
            text: "[herder] a note".into(),
            attachments: Vec::new(),
        };
        item("n", body, Some(message))
    }

    fn says(text: &str) -> EventBody {
        item("a", ItemBody::AssistantMessage { text: text.into() }, None)
    }

    fn done() -> EventBody {
        EventBody::TurnCompleted {
            turn_id: herder_protocol::TurnId::new("t"),
            usage: None,
        }
    }

    #[test]
    fn a_chats_prompt_is_answered_in_its_thread_and_work_from_it_reports_there() {
        let (alice, agent) = (PersonId::new("alice"), SessionId::new("agent"));
        let mut chats = Chats::default();
        let follow = |chats: &mut Chats, body| chats.follow(&alice, &agent, body);
        let entry = chats.agents.entry(agent.clone()).or_default();
        entry.sent.insert("p1".into(), thread("t1"));
        entry.sent.insert("p2".into(), thread("t2"));

        // The person writes the same text in the app meanwhile: its turn is not the chat's,
        // so nothing goes to a chat.
        assert_eq!(follow(&mut chats, prompt("app", "Fix the padding")), None);
        assert_eq!(follow(&mut chats, says("Hello")), None);
        assert_eq!(follow(&mut chats, done()), None);

        // The first prompt from a chat starts a turn, which starts work, and answers there.
        assert_eq!(follow(&mut chats, prompt("p1", "Fix the padding")), None);
        assert_eq!(
            chats.started_work(&agent, &SessionId::new("padding")),
            Some(thread("t1"))
        );
        assert_eq!(follow(&mut chats, says("On it.")), None);
        assert_eq!(
            follow(&mut chats, done()),
            Some((thread("t1"), "On it.".into(), true))
        );
        // The second; work it starts later is not counted as its.
        follow(&mut chats, prompt("p2", "And the colours"));
        assert_eq!(
            follow(&mut chats, done()),
            Some((thread("t2"), "Done.".into(), true))
        );
        assert_eq!(chats.started_work(&agent, &SessionId::new("later")), None);
        assert!(!chats.work.contains_key(&SessionId::new("later")));

        // A note about the padding work answers in its thread, one about other work in the
        // thread the person wrote in last, and a quiet one nowhere.
        follow(&mut chats, note("padding"));
        follow(&mut chats, says("The padding fix is merged."));
        assert_eq!(
            follow(&mut chats, done()),
            Some((thread("t1"), "The padding fix is merged.".into(), false))
        );
        follow(&mut chats, note("other"));
        follow(&mut chats, says("The nightly run failed."));
        assert_eq!(
            follow(&mut chats, done()),
            Some((thread("t2"), "The nightly run failed.".into(), false))
        );
        follow(&mut chats, note("other"));
        follow(&mut chats, says(QUIET));
        assert_eq!(follow(&mut chats, done()), None);
    }

    fn asks(id: &str) -> EventBody {
        EventBody::QuestionAsked {
            question_id: QuestionId::new(id),
            turn_id: herder_protocol::TurnId::new("t"),
            text: "A or B?".into(),
            choices: vec!["A".into(), "B".into()],
            multi_select: false,
            routed_to: Route::User,
            reason: None,
        }
    }

    #[test]
    fn a_question_goes_to_its_turns_thread_and_an_answer_from_a_chat_takes_the_turn() {
        let (alice, agent) = (PersonId::new("alice"), SessionId::new("agent"));
        let mut chats = Chats::default();
        let follow = |chats: &mut Chats, body| chats.follow(&alice, &agent, body);
        let open = |chats: &Chats| chats.agents[&agent].question.clone();
        let question = "A or B?\n\n• A\n• B\n\nReply here to answer.".to_owned();

        // A turn started in the app asks in no chat.
        follow(&mut chats, prompt("app", "Hi"));
        assert_eq!(follow(&mut chats, asks("q1")), None);
        assert_eq!(open(&chats), None);
        follow(&mut chats, done());

        // A turn a thread started asks there, ending its wait for an answer.
        chats
            .agents
            .entry(agent.clone())
            .or_default()
            .sent
            .insert("p1".into(), thread("t1"));
        follow(&mut chats, prompt("p1", "Fix it"));
        chats.started_work(&agent, &SessionId::new("work"));
        assert_eq!(
            follow(&mut chats, asks("q2")),
            Some((thread("t1"), question.clone(), true))
        );
        assert_eq!(open(&chats), Some((QuestionId::new("q2"), thread("t1"))));
        follow(&mut chats, done());
        assert_eq!(open(&chats), None, "a turn's end closes its question");

        // A note's turn asks in the work's thread; answered from another thread, the turn
        // answers there.
        follow(&mut chats, note("work"));
        assert_eq!(
            follow(&mut chats, asks("q3")),
            Some((thread("t1"), question, false))
        );
        chats.answered(&agent, &thread("t2"));
        assert_eq!(open(&chats), None);
        follow(&mut chats, says("Went with B."));
        assert_eq!(
            follow(&mut chats, done()),
            Some((thread("t2"), "Went with B.".into(), true))
        );

        // One answered in the app is no longer open.
        follow(&mut chats, note("work"));
        follow(&mut chats, asks("q4"));
        follow(
            &mut chats,
            EventBody::QuestionAnswered {
                question_id: QuestionId::new("q4"),
                answer: herder_protocol::Answer::Choice { index: 0 },
                answered_by: herder_protocol::Answerer::User,
            },
        );
        assert_eq!(open(&chats), None);
    }

    #[test]
    fn a_note_says_nothing_in_a_chat_before_its_person_wrote_in_one() {
        let (alice, agent) = (PersonId::new("alice"), SessionId::new("agent"));
        let mut chats = Chats::default();
        chats.follow(&alice, &agent, note("other"));
        chats.follow(&alice, &agent, says("Merged."));
        assert_eq!(chats.follow(&alice, &agent, done()), None);
    }

    #[test]
    fn a_long_message_is_quoted_on_one_line_and_cut() {
        assert_eq!(quote("one\ntwo   three"), "one two three");
        let long = "x".repeat(QUOTED + 10);
        assert_eq!(quote(&long).chars().count(), QUOTED + 1);
    }
}
