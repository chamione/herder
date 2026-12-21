//! Slack's agent experience: a turn shows working with Slack's own loading indicator and Stop
//! (`agents.sessions.setStatus`), its tool calls stream in as a plan of tasks
//! (`chat.startStream`, `chat.appendStream`, `chat.stopStream`), and a thread takes its
//! session's title (`agents.sessions.rename`).
//!
//! The streams run on a worker of their own, so a slow Slack never holds up the bot: it sends
//! each thread's steps queued meanwhile in one call.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use slack_morphism::errors::SlackClientError;
use slack_morphism::prelude::*;
use tokio::sync::{mpsc, oneshot};

use super::request;
use crate::bots::bridge::{Activity, Place, Step, StepState};

/// The most tasks one streamed message holds, as Slack allows.
pub const STREAM_TASKS: usize = 50;

/// How long a stream stays open before the next step starts another: Slack ends one ten
/// minutes after it starts.
pub const STREAM_FOR: Duration = Duration::from_secs(9 * 60);

/// Slack's errors that say the app or workspace has no agent experience, so it is not tried
/// again until the bot reconnects.
const UNAVAILABLE: [&str; 5] = [
    "feature_disabled",
    "missing_scope",
    "not_allowed_token_type",
    "unknown_method",
    "method_deprecated",
];

/// A bot's agent experience in Slack.
pub struct Agent {
    client: Arc<SlackHyperClient>,
    token: SlackApiToken,
    /// Whether Slack shows the bot's turns as an agent's; false once it said it does not.
    status: Arc<AtomicBool>,
    /// What the stream worker sends.
    ops: mpsc::UnboundedSender<Op>,
}

/// What the stream worker does.
enum Op {
    /// Shows `step` in `place`, for the turn `user_id` started.
    Step {
        place: Place,
        user_id: Option<String>,
        step: Step,
    },
    /// Ends the stream of `place`, then says so.
    Finish {
        place: Place,
        done: oneshot::Sender<()>,
    },
}

impl Agent {
    /// The agent experience of the bot of `token`, in the team `team_id`.
    pub fn new(client: Arc<SlackHyperClient>, token: SlackApiToken, team_id: String) -> Self {
        let (ops, queued) = mpsc::unbounded_channel();
        let worker = Streams {
            client: Arc::clone(&client),
            token: token.clone(),
            team_id,
            live: HashMap::new(),
            available: true,
        };
        tokio::spawn(worker.run(queued));
        Self {
            client,
            token,
            status: Arc::new(AtomicBool::new(true)),
            ops,
        }
    }

    /// Shows `activity` in `place` as the agent session's status; whether Slack took it.
    pub async fn activity(&self, place: &Place, user_id: Option<&str>, activity: Activity) -> bool {
        if !self.status.load(Ordering::Relaxed) {
            return false;
        }
        let status = match activity {
            Activity::Working => "processing",
            Activity::Waiting | Activity::Ready => {
                self.finish(place).await;
                if activity == Activity::Waiting {
                    "suspended"
                } else {
                    "active"
                }
            }
        };
        let mut ask = json!({
            "status": status,
            "channel_id": place.channel_id,
            "thread_ts": place.thread_id,
        });
        if let Some(user_id) = user_id {
            ask["initiator_user_id"] = json!(user_id);
        }
        let Ok(ask) = request::<SlackApiAgentsSessionsSetStatusRequest>(ask) else {
            return false;
        };
        match self
            .client
            .open_session(&self.token)
            .agents_sessions_set_status(&ask)
            .await
        {
            Ok(_) => true,
            Err(err) => {
                if unavailable(&err) {
                    self.status.store(false, Ordering::Relaxed);
                    tracing::info!(
                        "Slack shows no agent status for this app ({err}): posting working \
                         messages instead"
                    );
                } else {
                    tracing::warn!("cannot set a Slack agent session's status: {err}");
                }
                false
            }
        }
    }

    /// Queues `step` for the stream of `place`.
    pub fn step(&self, place: &Place, user_id: Option<&str>, step: &Step) {
        // A closed queue means the worker ended with the runtime.
        let _ = self.ops.send(Op::Step {
            place: place.clone(),
            user_id: user_id.map(str::to_owned),
            step: step.clone(),
        });
    }

    /// Names the agent session of `place` `title`.
    pub async fn title(&self, place: &Place, title: &str) {
        if !self.status.load(Ordering::Relaxed) {
            return;
        }
        let ask = SlackApiAgentsSessionsRenameRequest::new(title.chars().take(200).collect())
            .with_channel_id(place.channel_id.clone().into())
            .with_thread_ts(place.thread_id.clone().into());
        let renamed = self
            .client
            .open_session(&self.token)
            .agents_sessions_rename(&ask)
            .await;
        if let Err(err) = renamed {
            tracing::debug!("cannot rename a Slack agent session: {err}");
        }
    }

    /// Ends the stream of `place`, once the steps queued before are sent.
    async fn finish(&self, place: &Place) {
        let (done, finished) = oneshot::channel();
        let op = Op::Finish {
            place: place.clone(),
            done,
        };
        if self.ops.send(op).is_ok() {
            let _ = finished.await;
        }
    }
}

/// The stream worker.
struct Streams {
    client: Arc<SlackHyperClient>,
    token: SlackApiToken,
    team_id: String,
    /// The open stream of each thread.
    live: HashMap<Place, Live>,
    /// Whether Slack streams for the app; false once it said it does not.
    available: bool,
}

/// An open stream.
struct Live {
    /// Its message.
    ts: String,
    /// When it started.
    started: Instant,
    /// The ids of the tasks it shows.
    tasks: Vec<String>,
}

impl Streams {
    async fn run(mut self, mut queued: mpsc::UnboundedReceiver<Op>) {
        while let Some(op) = queued.recv().await {
            let mut ops = vec![op];
            while let Ok(op) = queued.try_recv() {
                ops.push(op);
            }
            for batch in batches(ops) {
                match batch {
                    Batch::Steps {
                        place,
                        user_id,
                        steps,
                    } => self.show(&place, user_id.as_deref(), steps).await,
                    Batch::Finish { place, done } => {
                        if let Some(live) = self.live.remove(&place) {
                            self.stop(&place, live).await;
                        }
                        let _ = done.send(());
                    }
                }
            }
        }
    }

    /// Shows `steps` in the stream of `place`, starting one when none is open or the open
    /// one is full or old.
    async fn show(&mut self, place: &Place, user_id: Option<&str>, steps: Vec<Step>) {
        if !self.available {
            return;
        }
        if let Some(live) = self.live.remove(place) {
            let new = steps
                .iter()
                .filter(|step| !live.tasks.contains(&step.id))
                .count();
            if live.started.elapsed() < STREAM_FOR && live.tasks.len() + new <= STREAM_TASKS {
                match self.append(place, &live, &steps).await {
                    Ok(()) => {
                        self.live.insert(place.clone(), with_tasks(live, &steps));
                        return;
                    }
                    // Slack ended it: the steps go in a new one.
                    Err(err) if code(&err) == Some("message_not_in_streaming_state") => {}
                    Err(err) => {
                        tracing::warn!("cannot stream a step to Slack: {err}");
                        self.live.insert(place.clone(), live);
                        return;
                    }
                }
            } else {
                self.stop(place, live).await;
            }
        }
        self.start(place, user_id, steps).await;
    }

    async fn start(&mut self, place: &Place, user_id: Option<&str>, steps: Vec<Step>) {
        let channel = !place.channel_id.starts_with('D');
        // Slack streams into a channel only for the person it is for.
        if channel && user_id.is_none() {
            return;
        }
        let mut chunks = vec![plan_title("Working…")];
        chunks.extend(steps.iter().map(task));
        let mut ask = json!({
            "channel": place.channel_id,
            "thread_ts": place.thread_id,
            "task_display_mode": "plan",
            "chunks": chunks,
        });
        if let Some(user_id) = user_id.filter(|_| channel) {
            ask["recipient_user_id"] = json!(user_id);
            ask["recipient_team_id"] = json!(self.team_id);
        }
        let Ok(ask) = request::<SlackApiChatStartStreamRequest>(ask) else {
            return;
        };
        match self
            .client
            .open_session(&self.token)
            .chat_start_stream(&ask)
            .await
        {
            Ok(started) => {
                let live = Live {
                    ts: started.ts.0,
                    started: Instant::now(),
                    tasks: Vec::new(),
                };
                self.live.insert(place.clone(), with_tasks(live, &steps));
            }
            Err(err) if unavailable(&err) => {
                self.available = false;
                tracing::info!("Slack streams nothing for this app ({err}): showing no steps");
            }
            Err(err) => tracing::warn!("cannot start a Slack stream: {err}"),
        }
    }

    async fn append(
        &self,
        place: &Place,
        live: &Live,
        steps: &[Step],
    ) -> Result<(), SlackClientError> {
        let ask = json!({
            "channel": place.channel_id,
            "ts": live.ts,
            "chunks": steps.iter().map(task).collect::<Vec<_>>(),
        });
        let Ok(ask) = request::<SlackApiChatAppendStreamRequest>(ask) else {
            return Ok(());
        };
        self.client
            .open_session(&self.token)
            .chat_append_stream(&ask)
            .await
            .map(|_| ())
    }

    async fn stop(&self, place: &Place, live: Live) {
        let ask = json!({
            "channel": place.channel_id,
            "ts": live.ts,
            "chunks": [plan_title(&took(live.tasks.len()))],
        });
        let Ok(ask) = request::<SlackApiChatStopStreamRequest>(ask) else {
            return;
        };
        let stopped = self
            .client
            .open_session(&self.token)
            .chat_stop_stream(&ask)
            .await;
        match stopped {
            Ok(_) => {}
            // Slack ended it already, ten minutes in.
            Err(err) if code(&err) == Some("message_not_in_streaming_state") => {}
            Err(err) => tracing::warn!("cannot end a Slack stream: {err}"),
        }
    }
}

/// What the worker does with the ops queued at once.
#[derive(Debug)]
enum Batch {
    /// Shows the steps of a thread, in one call.
    Steps {
        place: Place,
        user_id: Option<String>,
        steps: Vec<Step>,
    },
    Finish {
        place: Place,
        done: oneshot::Sender<()>,
    },
}

/// `ops` as the calls they make, in order: each thread's steps queued before its next finish
/// in one, with only the latest update of each step.
fn batches(ops: Vec<Op>) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    for op in ops {
        match op {
            Op::Step {
                place,
                user_id,
                step,
            } => {
                let open = batches.iter_mut().rev().find_map(|batch| match batch {
                    Batch::Steps {
                        place: at, steps, ..
                    } if *at == place => Some(Some(steps)),
                    Batch::Finish { place: at, .. } if *at == place => Some(None),
                    _ => None,
                });
                match open.flatten() {
                    Some(steps) => match steps.iter_mut().find(|known| known.id == step.id) {
                        Some(known) => *known = step,
                        None => steps.push(step),
                    },
                    None => batches.push(Batch::Steps {
                        place,
                        user_id,
                        steps: vec![step],
                    }),
                }
            }
            Op::Finish { place, done } => batches.push(Batch::Finish { place, done }),
        }
    }
    batches
}

/// `live`, showing `steps` too.
fn with_tasks(mut live: Live, steps: &[Step]) -> Live {
    for step in steps {
        if !live.tasks.contains(&step.id) {
            live.tasks.push(step.id.clone());
        }
    }
    live
}

/// `step` as a `task_update` chunk.
pub fn task(step: &Step) -> Value {
    let status = match step.state {
        StepState::Running => "in_progress",
        StepState::Done => "complete",
        StepState::Failed => "error",
    };
    json!({ "type": "task_update", "id": step.id, "title": step.title, "status": status })
}

/// A `plan_update` chunk titling the plan `title`.
fn plan_title(title: &str) -> Value {
    json!({ "type": "plan_update", "title": title })
}

/// The title of a finished plan of `tasks` tasks.
pub fn took(tasks: usize) -> String {
    match tasks {
        1 => "1 step".to_owned(),
        n => format!("{n} steps"),
    }
}

fn code(err: &SlackClientError) -> Option<&str> {
    match err {
        SlackClientError::ApiError(api) => Some(api.code.as_str()),
        _ => None,
    }
}

fn unavailable(err: &SlackClientError) -> bool {
    code(err).is_some_and(|code| UNAVAILABLE.contains(&code))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(channel_id: &str) -> Place {
        Place {
            channel_id: channel_id.into(),
            thread_id: "1761400000.000100".into(),
        }
    }

    fn step(id: &str, state: StepState) -> Op {
        Op::Step {
            place: place("D1"),
            user_id: None,
            step: Step {
                id: id.into(),
                title: format!("Ran `{id}`"),
                state,
            },
        }
    }

    #[test]
    fn steps_queued_together_go_in_one_call_with_their_latest_updates() {
        let (done, _) = oneshot::channel();
        let ops = vec![
            step("a", StepState::Running),
            step("b", StepState::Running),
            step("a", StepState::Done),
            Op::Finish {
                place: place("D1"),
                done,
            },
            step("c", StepState::Running),
        ];
        let batches = batches(ops);
        let [
            Batch::Steps { steps, .. },
            Batch::Finish { .. },
            Batch::Steps { steps: after, .. },
        ] = batches.as_slice()
        else {
            panic!("batched as {batches:#?}");
        };
        let states: Vec<_> = steps.iter().map(|s| (s.id.as_str(), s.state)).collect();
        assert_eq!(states, [("a", StepState::Done), ("b", StepState::Running)]);
        assert_eq!(after[0].id, "c");
    }

    #[test]
    fn a_step_is_a_task_update_chunk() {
        let chunk = task(&Step {
            id: "item-1".into(),
            title: "Read `main.rs`".into(),
            state: StepState::Failed,
        });
        assert_eq!(
            chunk,
            json!({
                "type": "task_update",
                "id": "item-1",
                "title": "Read `main.rs`",
                "status": "error",
            })
        );
        // Slack's own type reads it, so the request builds.
        let _: SlackStreamChunk = serde_json::from_value(chunk).unwrap();
        assert_eq!(took(1), "1 step");
        assert_eq!(took(3), "3 steps");
    }
}
