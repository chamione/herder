//! Push notifications: the hub tells people's devices, through the Apple Push Notification
//! service, when a session needs them or answered them ([`herder_protocol::push`]).
//!
//! The hub sees every host's journal as it replicates, so it alone decides what to push, and
//! it alone holds the APNs key: a token-based `.p8` key, its key id and the developer team's
//! id, read from [`KEY_ENV`], [`KEY_ID_ENV`] and [`TEAM_ID_ENV`] at start ([`ApnsKey`]).
//! Without them the hub says so once and pushes nothing.
//!
//! What starts a push is an event new to the hub ([`triggers`]): a top-level session's,
//! not a bot's or a child's, status turning to `needs_you`, or a turn a user's prompt started
//! completing. An event re-sent after a reconnect is not new, and one older than [`MAX_AGE`]
//! is a backlog the host sends after being away, which nobody waits on any more. Each goes
//! to every client device registered on the hub ([`Auth::push_registrations`]): every person
//! the hub knows sees all of its sessions. A token APNs calls gone is dropped.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use herder_protocol::{
    EventBody, HostId, ItemBody, JournalRecord, PUSH_CATEGORY, PUSH_HOST_KEY, PUSH_SESSION_KEY,
    PushEnvironment, PushRegistration, SessionId, SessionStatus, SessionSummary, Timestamp,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::Request;
use hyper::body::Bytes;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use serde_json::json;
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::{HubStore, blocking};
use crate::auth::Auth;

/// The APNs auth key, the `.p8` file's text.
pub const KEY_ENV: &str = "HERDER_APNS_KEY";
/// The APNs auth key's id, as the developer portal shows it.
pub const KEY_ID_ENV: &str = "HERDER_APNS_KEY_ID";
/// The id of the developer team the key belongs to.
pub const TEAM_ID_ENV: &str = "HERDER_APNS_TEAM_ID";

/// Age past which an event is a backlog, not news.
const MAX_AGE: Duration = Duration::from_secs(10 * 60);
/// Most characters of a notification's body.
const BODY_CHARS: usize = 200;
/// Most lines of a notification's body.
const BODY_LINES: usize = 3;
/// How far back from the event that starts a push the hub looks for what to say.
const LOOK_BACK: u64 = 500;
/// How long the hub signs with one provider token; APNs takes one for up to an hour and
/// refuses a new one more often than every 20 minutes.
const TOKEN_TTL: Duration = Duration::from_secs(50 * 60);
/// How long one send may take.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// The key the hub signs its provider tokens with.
pub struct ApnsKey {
    key_id: String,
    team_id: String,
    key: EcdsaKeyPair,
    rng: SystemRandom,
}

impl ApnsKey {
    /// The key in [`KEY_ENV`], [`KEY_ID_ENV`] and [`TEAM_ID_ENV`]; `None` when none of them
    /// is set, an error when only some are or the key is not one.
    pub fn from_env() -> Result<Option<Self>> {
        let var = |name| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        match (var(KEY_ENV), var(KEY_ID_ENV), var(TEAM_ID_ENV)) {
            (None, None, None) => Ok(None),
            (Some(pem), Some(key_id), Some(team_id)) => {
                Self::new(&pem, &key_id, &team_id).map(Some)
            }
            _ => bail!("set all of {KEY_ENV}, {KEY_ID_ENV} and {TEAM_ID_ENV}, or none"),
        }
    }

    /// The key in a `.p8` file's text `pem`, with its id and its team's. The text may be on
    /// one line, as an environment file has it, with or without its `-----BEGIN` and
    /// `-----END` lines.
    pub fn new(pem: &str, key_id: &str, team_id: &str) -> Result<Self> {
        let base64: String = pem
            .split("-----")
            .filter(|part| !part.contains("PRIVATE KEY"))
            .collect::<String>()
            .replace("\\n", "")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let der = STANDARD
            .decode(base64)
            .context("the APNs key is not the text of a .p8 file")?;
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng)
            .map_err(|err| anyhow!("the APNs key is not a P-256 key in a .p8 file: {err}"))?;
        Ok(Self {
            key_id: key_id.to_owned(),
            team_id: team_id.to_owned(),
            key,
            rng,
        })
    }

    /// A provider token issued at `iat`, in seconds since the epoch: an ES256 JWT.
    fn token(&self, iat: i64) -> Result<String> {
        let header = json!({ "alg": "ES256", "kid": self.key_id });
        let claims = json!({ "iss": self.team_id, "iat": iat });
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self
            .key
            .sign(&self.rng, signed.as_bytes())
            .map_err(|_| anyhow!("cannot sign with the APNs key"))?;
        Ok(format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(signature.as_ref())
        ))
    }
}

/// A notification to push about one session.
#[derive(Clone, Debug, PartialEq)]
pub struct Notification {
    /// The host the session runs on.
    pub host_id: HostId,
    /// The session.
    pub session_id: SessionId,
    /// The session's title.
    pub title: String,
    /// What it asks, or the start of what it answered, as plain text.
    pub body: String,
}

impl Notification {
    /// The APNs payload.
    pub fn payload(&self) -> serde_json::Value {
        json!({
            "aps": {
                "alert": { "title": self.title, "body": self.body },
                "sound": "default",
                "category": PUSH_CATEGORY,
                "thread-id": self.session_id.as_str(),
            },
            PUSH_HOST_KEY: self.host_id.as_str(),
            PUSH_SESSION_KEY: self.session_id.as_str(),
        })
    }
}

/// What came of one send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// APNs took it.
    Sent,
    /// The token is no longer valid for the topic: drop it.
    Gone,
    /// Not sent, for the reason given; the token stays.
    Failed(String),
}

/// Where notifications go: APNs, or a fake in tests.
pub trait Transport: Send + Sync + 'static {
    /// Sends `notification` to the device `to` registered.
    fn send<'a>(
        &'a self,
        to: &'a PushRegistration,
        notification: &'a Notification,
    ) -> Pin<Box<dyn Future<Output = Delivery> + Send + 'a>>;
}

/// APNs, over HTTP/2.
pub struct Apns {
    key: ApnsKey,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
    /// The provider token, and when it was signed.
    bearer: Mutex<Option<(String, Instant)>>,
}

impl Apns {
    /// A client signing with `key`.
    pub fn new(key: ApnsKey) -> Result<Self> {
        // The hub's image has no CA bundle: check APNs against the web's CAs, as the hub does
        // its other peers.
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let provider = crate::ring_provider();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_only()
            .enable_http2()
            .build();
        let client = Client::builder(TokioExecutor::new())
            .http2_only(true)
            .build(https);
        Ok(Self {
            key,
            client,
            bearer: Mutex::new(None),
        })
    }

    /// The provider token to send with, signing a new one when the last is old.
    fn bearer(&self) -> Result<String> {
        let mut bearer = self.bearer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((token, at)) = bearer.as_ref()
            && at.elapsed() < TOKEN_TTL
        {
            return Ok(token.clone());
        }
        let token = self.key.token(Timestamp::now().as_second())?;
        *bearer = Some((token.clone(), Instant::now()));
        Ok(token)
    }

    async fn deliver(&self, to: &PushRegistration, notification: &Notification) -> Delivery {
        let bearer = match self.bearer() {
            Ok(bearer) => bearer,
            Err(err) => return Delivery::Failed(format!("{err:#}")),
        };
        let host = match to.environment {
            PushEnvironment::Production => "api.push.apple.com",
            PushEnvironment::Sandbox => "api.sandbox.push.apple.com",
        };
        let request = Request::post(format!("https://{host}/3/device/{}", to.token))
            .header("authorization", format!("bearer {bearer}"))
            .header("apns-topic", &to.topic)
            .header("apns-push-type", "alert")
            .header("apns-priority", "10")
            .header("apns-collapse-id", notification.session_id.as_str())
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(notification.payload().to_string())));
        let request = match request {
            Ok(request) => request,
            Err(err) => return Delivery::Failed(format!("cannot build the request: {err}")),
        };
        let response = match tokio::time::timeout(SEND_TIMEOUT, self.client.request(request)).await
        {
            Ok(Ok(response)) => response,
            Ok(Err(err)) => return Delivery::Failed(format!("cannot reach APNs: {err}")),
            Err(_) => return Delivery::Failed("APNs did not answer in time".into()),
        };
        let status = response.status().as_u16();
        let body = Limited::new(response.into_body(), 64 * 1024)
            .collect()
            .await;
        let reason = body
            .ok()
            .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body.to_bytes()).ok())
            .and_then(|body| body.get("reason")?.as_str().map(str::to_owned))
            .unwrap_or_default();
        if matches!(
            reason.as_str(),
            "ExpiredProviderToken" | "InvalidProviderToken"
        ) {
            *self.bearer.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
        delivery(status, &reason)
    }
}

impl Transport for Apns {
    fn send<'a>(
        &'a self,
        to: &'a PushRegistration,
        notification: &'a Notification,
    ) -> Pin<Box<dyn Future<Output = Delivery> + Send + 'a>> {
        Box::pin(self.deliver(to, notification))
    }
}

/// What APNs' answer, its HTTP `status` and the `reason` its body gives, means for the token.
fn delivery(status: u16, reason: &str) -> Delivery {
    match (status, reason) {
        (200, _) => Delivery::Sent,
        (410, _) | (400, "BadDeviceToken" | "DeviceTokenNotForTopic") => Delivery::Gone,
        (status, "") => Delivery::Failed(format!("APNs answered {status}")),
        (status, reason) => Delivery::Failed(format!("APNs answered {status}: {reason}")),
    }
}

/// What a fresh event of a session asks the hub to push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// The session's status turned to `needs_you` at this seq.
    NeedsYou(u64),
    /// A turn completed at this seq.
    Answered(u64),
}

/// What `fresh`, events new to the hub, ask it to push, given the time is `now`.
pub(crate) fn triggers(fresh: &[JournalRecord], now: Timestamp) -> Vec<Trigger> {
    let oldest = now.as_millisecond() - i64::try_from(MAX_AGE.as_millis()).unwrap_or(i64::MAX);
    fresh
        .iter()
        .filter(|record| record.at.as_millisecond() >= oldest)
        .filter_map(|record| match record.body.event_type() {
            "session_status_changed" => match record.body.decode() {
                EventBody::SessionStatusChanged {
                    status: SessionStatus::NeedsYou,
                    ..
                } => Some(Trigger::NeedsYou(record.seq)),
                _ => None,
            },
            "turn_completed" => Some(Trigger::Answered(record.seq)),
            _ => None,
        })
        .collect()
}

/// The notification `trigger` pushes about `host`'s session `summary`, from `window`, the
/// session's events up to the trigger's, oldest first; `None` when it pushes none: for a
/// child's or a bot's session, and for a turn no user's prompt started.
pub(crate) fn notification(
    host: &HostId,
    summary: &SessionSummary,
    window: &[JournalRecord],
    trigger: Trigger,
) -> Option<Notification> {
    if summary.parent.is_some() || summary.origin.is_some() {
        return None;
    }
    let (Trigger::NeedsYou(seq) | Trigger::Answered(seq)) = trigger;
    let mut before = window
        .iter()
        .rev()
        .filter(|record| record.seq <= seq)
        .map(|record| (record.by.is_some(), record.body.decode()));
    let body = match trigger {
        Trigger::NeedsYou(_) => before
            .find_map(|(_, body)| match body {
                EventBody::QuestionAsked { text, .. } => Some(plain(&text)),
                EventBody::ApprovalRequested { summary, .. } => Some(plain(&summary)),
                EventBody::TurnFailed { error, .. } => Some(plain(&error.message)),
                _ => None,
            })
            .unwrap_or_else(|| "Needs you".to_owned()),
        Trigger::Answered(_) => {
            let (_, EventBody::TurnCompleted { turn_id, .. }) = before.next()? else {
                return None;
            };
            let mut reply = None;
            let mut by_user = false;
            for (by, body) in before {
                let EventBody::ItemAdded { item } = body else {
                    continue;
                };
                if item.turn_id != turn_id {
                    continue;
                }
                match item.body {
                    ItemBody::AssistantMessage { text } if reply.is_none() => {
                        reply = Some(plain(&text));
                    }
                    ItemBody::UserMessage { .. } => {
                        by_user = by && item.agent_message.is_none() && item.follow_up.is_none();
                        break;
                    }
                    _ => {}
                }
            }
            if !by_user {
                return None;
            }
            reply
                .filter(|reply| !reply.is_empty())
                .unwrap_or_else(|| "Done".to_owned())
        }
    };
    let title = summary
        .title
        .clone()
        .or_else(|| summary.task.clone())
        .unwrap_or_else(|| "herder".to_owned());
    Some(Notification {
        host_id: host.clone(),
        session_id: summary.session_id.clone(),
        title,
        body,
    })
}

/// The first [`BODY_LINES`] lines of `markdown`'s prose, without its markup and code
/// blocks, cut to [`BODY_CHARS`] characters.
pub(crate) fn plain(markdown: &str) -> String {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut text = String::new();
    let mut in_code = false;
    for event in Parser::new(markdown) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Text(part) | Event::Code(part) if !in_code => text.push_str(&part),
            Event::SoftBreak | Event::HardBreak => text.push('\n'),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item) => {
                text.push('\n');
            }
            _ => {}
        }
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(BODY_LINES + 1)
        .collect();
    let more = lines.len() > BODY_LINES;
    let mut body = lines[..lines.len().min(BODY_LINES)].join("\n");
    if body.chars().count() > BODY_CHARS {
        body = body.chars().take(BODY_CHARS - 1).collect::<String>();
        body = body.trim_end().to_owned();
        body.push('…');
    } else if more {
        body.push('…');
    }
    body
}

/// Pushes what hosts' replicated events call for.
#[derive(Clone)]
pub(crate) struct Pusher {
    auth: Arc<Auth>,
    store: Arc<Mutex<HubStore>>,
    /// Where notifications go; until it is set, none are sent.
    transport: Arc<OnceLock<Arc<dyn Transport>>>,
}

impl Pusher {
    /// Pushes nothing until [`Pusher::use_transport`].
    pub(crate) fn new(auth: Arc<Auth>, store: Arc<Mutex<HubStore>>) -> Self {
        Self {
            auth,
            store,
            transport: Arc::default(),
        }
    }

    /// Pushes through `transport` from now on; once.
    pub(crate) fn use_transport(&self, transport: Arc<dyn Transport>) -> Result<()> {
        self.transport
            .set(transport)
            .map_err(|_| anyhow!("the hub pushes through one APNs client"))
    }

    /// Pushes what `fresh`, events of `host`'s session `session_id` the hub just stored and
    /// held none of before, call for, in the background.
    pub(crate) fn stored(&self, host: &HostId, session_id: &SessionId, fresh: &[JournalRecord]) {
        let Some(transport) = self.transport.get().cloned() else {
            return;
        };
        let triggers = triggers(fresh, Timestamp::now());
        if triggers.is_empty() {
            return;
        }
        let registrations = self.auth.push_registrations();
        if registrations.is_empty() {
            return;
        }
        let (pusher, host, session_id) = (self.clone(), host.clone(), session_id.clone());
        tokio::spawn(async move {
            let notifications = match pusher.notifications(host, session_id, triggers).await {
                Ok(notifications) => notifications,
                Err(err) => return warn!("cannot read what to push: {err:#}"),
            };
            for notification in &notifications {
                for (device_id, registration) in &registrations {
                    match transport.send(registration, notification).await {
                        Delivery::Sent => {
                            debug!(%device_id, session_id = %notification.session_id, "pushed");
                        }
                        Delivery::Gone => {
                            info!(%device_id, "APNs says the device's push token is gone; dropping it");
                            if let Err(err) =
                                pusher.auth.drop_push_token(device_id, &registration.token)
                            {
                                warn!(%device_id, "cannot drop a push token: {err:#}");
                            }
                        }
                        Delivery::Failed(why) => {
                            warn!(%device_id, "cannot push a notification: {why}");
                        }
                    }
                }
            }
        });
    }

    /// The notifications `triggers` of `host`'s session `session_id` push.
    async fn notifications(
        &self,
        host: HostId,
        session_id: SessionId,
        triggers: Vec<Trigger>,
    ) -> Result<Vec<Notification>> {
        blocking(&self.store, move |store| {
            let Some(summary) = store.summary(&host, &session_id)? else {
                return Ok(Vec::new());
            };
            let mut notifications = Vec::new();
            for trigger in triggers {
                let (Trigger::NeedsYou(seq) | Trigger::Answered(seq)) = trigger;
                let after = seq.saturating_sub(LOOK_BACK);
                let window = store.records(&host, &session_id, after, LOOK_BACK as usize)?;
                notifications.extend(notification(&host, &summary, &window, trigger));
            }
            Ok(notifications)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::{
        Batch, ErrorClass, Item, ItemId, ProjectId, RawEventBody, Role, Route, TurnError, TurnId,
        UserId,
    };
    use ring::signature::{ECDSA_P256_SHA256_FIXED, KeyPair, UnparsedPublicKey};

    use super::*;

    /// A transport that records what it is given, and answers `answer`.
    struct Fake {
        sent: Mutex<Vec<(String, Notification)>>,
        answer: Delivery,
    }

    impl Transport for Fake {
        fn send<'a>(
            &'a self,
            to: &'a PushRegistration,
            notification: &'a Notification,
        ) -> Pin<Box<dyn Future<Output = Delivery> + Send + 'a>> {
            self.sent
                .lock()
                .unwrap()
                .push((to.token.clone(), notification.clone()));
            Box::pin(std::future::ready(self.answer.clone()))
        }
    }

    fn record(seq: u64, by: Option<&str>, body: EventBody) -> JournalRecord {
        JournalRecord {
            seq,
            at: Timestamp::now(),
            by: by.map(UserId::new),
            body: RawEventBody::encode(&body).unwrap(),
        }
    }

    fn item(turn: &str, body: ItemBody) -> EventBody {
        EventBody::ItemAdded {
            item: Item {
                agent_message: None,
                follow_up: None,
                parent_call_id: None,
                id: ItemId::new(format!("i-{turn}")),
                turn_id: TurnId::new(turn),
                body,
            },
        }
    }

    fn summary() -> SessionSummary {
        SessionSummary {
            session_id: SessionId::new("s1"),
            project_id: ProjectId::new("p"),
            chat: false,
            repo: "/repo".into(),
            branch: None,
            status: SessionStatus::Idle,
            prs: Vec::new(),
            parent: None,
            parent_host: None,
            task: None,
            title: Some("Fix the login".into()),
            summary: None,
            head_seq: 0,
            updated_at: Timestamp::now(),
            origin: None,
            personal_agent: None,
            schedule_run: None,
        }
    }

    /// A user's prompt, the agent's answer, and the turn's end, from seq `first`.
    fn answered_turn(first: u64, turn: &str, by: Option<&str>, reply: &str) -> Vec<JournalRecord> {
        vec![
            record(
                first,
                by,
                item(
                    turn,
                    ItemBody::UserMessage {
                        text: "Why?".into(),
                        attachments: Vec::new(),
                    },
                ),
            ),
            record(
                first + 1,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new(turn),
                },
            ),
            record(
                first + 2,
                None,
                item(turn, ItemBody::AssistantMessage { text: reply.into() }),
            ),
            record(
                first + 3,
                None,
                EventBody::TurnCompleted {
                    turn_id: TurnId::new(turn),
                    usage: None,
                },
            ),
        ]
    }

    #[test]
    fn markdown_becomes_three_short_lines_of_prose() {
        let reply = "# Done\n\nI fixed **the bug** in `login`.\n\n```rust\nlet secret = 1;\n```\n\n\
                     - one\n- two\n- three";
        assert_eq!(plain(reply), "Done\nI fixed the bug in login.\none…");
        let long = "word ".repeat(100);
        let cut = plain(&long);
        assert_eq!(cut.chars().count(), BODY_CHARS);
        assert!(cut.ends_with('…'));
        assert_eq!(plain("Just this."), "Just this.");
    }

    #[test]
    fn needing_you_and_answering_a_user_start_pushes_but_old_events_do_not() {
        let mut fresh = answered_turn(1, "t1", Some("u1"), "ok");
        fresh.push(record(
            5,
            None,
            EventBody::SessionStatusChanged {
                status: SessionStatus::NeedsYou,
                retry_at: None,
            },
        ));
        fresh.push(record(
            6,
            None,
            EventBody::SessionStatusChanged {
                status: SessionStatus::Idle,
                retry_at: None,
            },
        ));
        assert_eq!(
            triggers(&fresh, Timestamp::now()),
            vec![Trigger::Answered(4), Trigger::NeedsYou(5)]
        );
        let later = Timestamp::now() + MAX_AGE + Duration::from_secs(1);
        assert!(triggers(&fresh, later).is_empty());
    }

    #[test]
    fn a_reply_is_pushed_only_for_a_users_prompt_of_a_top_level_session() {
        let host = HostId::new("h1");
        let mut window = answered_turn(1, "t1", Some("u1"), "ok");
        window.extend(answered_turn(5, "t2", Some("u1"), "**Fixed** it."));
        let pushed = notification(&host, &summary(), &window, Trigger::Answered(8)).unwrap();
        assert_eq!(
            pushed,
            Notification {
                host_id: host.clone(),
                session_id: SessionId::new("s1"),
                title: "Fix the login".into(),
                body: "Fixed it.".into(),
            }
        );
        let payload = pushed.payload();
        assert_eq!(payload["aps"]["category"], PUSH_CATEGORY);
        assert_eq!(payload["aps"]["thread-id"], "s1");
        assert_eq!(payload[PUSH_HOST_KEY], "h1");
        assert_eq!(payload[PUSH_SESSION_KEY], "s1");
        assert_eq!(payload["aps"]["alert"]["title"], "Fix the login");

        // No user started the turn: a child's report, say.
        let unprompted = answered_turn(1, "t1", None, "ok");
        assert_eq!(
            notification(&host, &summary(), &unprompted, Trigger::Answered(4)),
            None
        );
        // A child's session, and a bot's, push nothing.
        let child = SessionSummary {
            parent: Some(SessionId::new("p")),
            ..summary()
        };
        assert_eq!(
            notification(&host, &child, &window, Trigger::Answered(8)),
            None
        );
    }

    #[test]
    fn needing_you_says_what_it_asks() {
        let host = HostId::new("h1");
        let asked = |body: EventBody| {
            vec![
                record(1, None, body),
                record(
                    2,
                    None,
                    EventBody::SessionStatusChanged {
                        status: SessionStatus::NeedsYou,
                        retry_at: None,
                    },
                ),
            ]
        };
        let question = asked(EventBody::QuestionAsked {
            question_id: herder_protocol::QuestionId::new("q"),
            turn_id: TurnId::new("t"),
            text: "Which *branch*?".into(),
            choices: Vec::new(),
            multi_select: false,
            routed_to: Route::User,
            reason: None,
        });
        let failed = asked(EventBody::TurnFailed {
            turn_id: TurnId::new("t"),
            error: TurnError {
                class: ErrorClass::Unreachable,
                message: "The provider is down.".into(),
            },
        });
        for (window, body) in [
            (question, "Which branch?"),
            (failed, "The provider is down."),
        ] {
            let pushed = notification(&host, &summary(), &window, Trigger::NeedsYou(2)).unwrap();
            assert_eq!(pushed.body, body);
        }
    }

    #[test]
    fn a_provider_token_is_an_es256_jwt_by_the_key() {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(pkcs8.as_ref())
        );
        let key = ApnsKey::new(&pem, "KEY123", "TEAM456").unwrap();
        // On one line, as an environment file holds it.
        ApnsKey::new(&pem.replace('\n', "\\n"), "KEY123", "TEAM456").unwrap();
        ApnsKey::new(&STANDARD.encode(pkcs8.as_ref()), "KEY123", "TEAM456").unwrap();
        let token = key.token(1_700_000_000).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        let part = |n: usize| -> serde_json::Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[n]).unwrap()).unwrap()
        };
        assert_eq!(part(0), json!({ "alg": "ES256", "kid": "KEY123" }));
        assert_eq!(part(1), json!({ "iss": "TEAM456", "iat": 1_700_000_000 }));
        let public = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key.key.public_key());
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        public
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .unwrap();
        assert!(ApnsKey::new("not a key", "K", "T").is_err());
    }

    #[test]
    fn apns_answers_decide_whether_a_token_stays() {
        assert_eq!(delivery(200, ""), Delivery::Sent);
        assert_eq!(delivery(410, "Unregistered"), Delivery::Gone);
        assert_eq!(delivery(400, "BadDeviceToken"), Delivery::Gone);
        assert!(matches!(
            delivery(429, "TooManyRequests"),
            Delivery::Failed(_)
        ));
        assert!(matches!(
            delivery(403, "ExpiredProviderToken"),
            Delivery::Failed(_)
        ));
    }

    /// The hub with `fake` as APNs, a session `s1` of host `h1`, and one device registered
    /// with token `aa`.
    fn hub(
        fake: Option<Arc<Fake>>,
    ) -> (tempfile::TempDir, Pusher, Arc<Auth>, Arc<Mutex<HubStore>>) {
        let tmp = tempfile::tempdir().unwrap();
        let auth = Arc::new(Auth::open(tmp.path()).unwrap());
        let device = auth.legacy_user("alice", Role::Owner, "fp-a");
        auth.set_push(
            &device.device_id,
            Some(PushRegistration {
                token: "aa".into(),
                environment: PushEnvironment::Production,
                topic: "sh.herder.Herder".into(),
            }),
        )
        .unwrap();
        let mut store = HubStore::open(tmp.path().join("hub.db")).unwrap();
        store.put_summary(&HostId::new("h1"), &summary()).unwrap();
        let store = Arc::new(Mutex::new(store));
        let pusher = Pusher::new(Arc::clone(&auth), Arc::clone(&store));
        if let Some(fake) = fake {
            pusher.use_transport(fake).unwrap();
        }
        (tmp, pusher, auth, store)
    }

    /// Stores `events` of `h1`'s `s1` as replication does, and tells `pusher`.
    fn replicate(pusher: &Pusher, store: &Mutex<HubStore>, events: Vec<JournalRecord>) {
        let (host, session_id) = (HostId::new("h1"), SessionId::new("s1"));
        let mut store = store.lock().unwrap();
        let held = store.held(&host, &session_id).unwrap();
        let batch = Batch {
            session_id: session_id.clone(),
            events,
        };
        store.append(&host, &batch).unwrap();
        drop(store);
        let fresh = batch.events.partition_point(|event| event.seq <= held);
        pusher.stored(&host, &session_id, &batch.events[fresh..]);
    }

    async fn settle() {
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_push_per_answer_none_for_a_resend_and_a_gone_token_is_dropped() {
        let fake = Arc::new(Fake {
            sent: Mutex::default(),
            answer: Delivery::Sent,
        });
        let (_tmp, pusher, auth, store) = hub(Some(Arc::clone(&fake)));
        let turn = answered_turn(1, "t1", Some("u1"), "All green.");
        replicate(&pusher, &store, turn.clone());
        settle().await;
        // The same batch again, after a reconnect.
        replicate(&pusher, &store, turn);
        settle().await;
        let sent = fake.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "aa");
        assert_eq!(sent[0].1.body, "All green.");

        let gone = Arc::new(Fake {
            sent: Mutex::default(),
            answer: Delivery::Gone,
        });
        let (_tmp, pusher, auth2, store) = hub(Some(Arc::clone(&gone)));
        replicate(&pusher, &store, answered_turn(1, "t1", Some("u1"), "ok"));
        settle().await;
        assert_eq!(gone.sent.lock().unwrap().len(), 1);
        assert!(auth2.push_registrations().is_empty());
        assert_eq!(auth.push_registrations().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn without_a_key_or_a_registration_nothing_is_sent() {
        let (_tmp, pusher, _auth, store) = hub(None);
        replicate(&pusher, &store, answered_turn(1, "t1", Some("u1"), "ok"));
        settle().await;

        let fake = Arc::new(Fake {
            sent: Mutex::default(),
            answer: Delivery::Sent,
        });
        let (_tmp, pusher, auth, store) = hub(Some(Arc::clone(&fake)));
        let (device_id, _) = auth.push_registrations().remove(0);
        auth.set_push(&device_id, None).unwrap();
        replicate(&pusher, &store, answered_turn(1, "t1", Some("u1"), "ok"));
        settle().await;
        assert!(fake.sent.lock().unwrap().is_empty());
    }
}
