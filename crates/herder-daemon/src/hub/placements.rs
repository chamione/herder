//! Sessions the hub places on the best machine (`docs/specs/personal-agent.md`, It runs on
//! the best machine): a person, or their agent through its host, asks for a session with
//! `place_session`, and the hub picks the host by the rules it picks one for a scheduled run
//! or a child with `needs` by ([`Schedules::place_for`]), but among the connected machines the
//! person is on: those marked 24/7, or every one while none of them is marked; whatever the
//! hub's integrations ([`Machines::Usable`]). It sends it the session to create, and follows
//! it.
//!
//! Each turn of [`Placements::run`], every [`TICK`] and on every change, each waiting request
//! goes to the host the placement picks, which creates the session as the person and answers.
//! A host that refuses, or does not answer in time ([`answer_within`]), is passed over for that
//! request for [`PASSED_FOR`], and the request waits again. While no host fits, the request
//! waits with the first placement rule no host passes, for the person to see.
//!
//! Requests live in memory only: a restart of the hub drops those still waiting. Placed ones
//! stay listed for [`KEPT_FOR`], so a client that asked can open the session. Clients get
//! every request in `placements` whenever one changes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, ErrorInfo, HostId, HubMessage, PersonId,
    PlacedSessionOutcome, PlacedSessionResult, PlacedSessionStart, Placement, PlacementId,
    PlacementSpec, PlacementState, Role, Timestamp, UserId, WaitReason,
};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::info;

use super::schedules::{Carries, Machines, OFFER_TIMEOUT, Schedules, Work};
use crate::auth::Auth;
use crate::fanout::Fanout;
use crate::session::attachments;

/// How often waiting requests are looked at besides when something changed.
const TICK: Duration = Duration::from_secs(1);

/// How long a host that refused a request, or did not answer, is passed over for it.
const PASSED_FOR: Duration = Duration::from_secs(60);

/// How fast a host is taken to receive a prompt's images and files at least, in bytes a
/// second: it has that much longer than [`OFFER_TIMEOUT`] to answer, so a request is not sent
/// to a second host while the first still reads it.
const UPLOAD_RATE: u64 = 256 * 1024;

/// The most bytes of images and files the hub holds, in memory, for requests not placed yet.
const MAX_HELD: u64 = 64 * 1024 * 1024;

/// How long a placed request stays listed.
const KEPT_FOR: Duration = Duration::from_secs(10 * 60);

/// The hub's sessions placed on the best machine.
pub(crate) struct Placements {
    schedules: Arc<Schedules>,
    auth: Arc<Auth>,
    fanout: Arc<Fanout>,
    /// Woken on every change [`Self::run`] acts on.
    wake: Notify,
    state: Mutex<Vec<Request>>,
}

/// A request, oldest first in the state.
struct Request {
    placement: Placement,
    spec: PlacementSpec,
    /// While it is starting: until when the host it went to has to answer.
    answer_by: Option<Instant>,
    /// The hosts passed over for it, each until when.
    passed: HashMap<HostId, Instant>,
    /// The hosts it was sent to: one may answer after the hub gave up on it.
    sent_to: HashSet<HostId>,
    /// When it was placed.
    placed_at: Option<Instant>,
}

impl Placements {
    pub(crate) fn new(schedules: Arc<Schedules>, auth: Arc<Auth>, fanout: Arc<Fanout>) -> Self {
        Self {
            schedules,
            auth,
            fanout,
            wake: Notify::new(),
            state: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Request>> {
        // Every change is a few field writes, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Places waiting requests until `shutdown`.
    pub(crate) async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        self.fanout.placements(Vec::new());
        loop {
            self.dispatch();
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(TICK) => {}
            }
        }
    }

    /// Sends each waiting request to the host the placement picks, takes back those whose
    /// host did not answer in time, drops placed ones listed long enough, and tells clients.
    fn dispatch(&self) {
        let now = Instant::now();
        let mut requests = self.lock();
        requests.retain(|request| request.placed_at.is_none_or(|at| now < at + KEPT_FOR));
        // What each host is still being sent: a request goes to it after those before.
        let mut sending: HashMap<HostId, u64> = HashMap::new();
        for request in requests.iter() {
            if let PlacementState::Starting { host_id } = &request.placement.state {
                *sending.entry(host_id.clone()).or_default() += attached(&request.spec);
            }
        }
        for request in requests.iter_mut() {
            if let PlacementState::Starting { host_id } = &request.placement.state {
                if request.answer_by.is_some_and(|by| by > now) {
                    continue;
                }
                info!(placement_id = %request.placement.placement_id, %host_id, "a host did not answer a placed session");
                let host = host_id.clone();
                request.pass_over(host, now);
            }
            if !matches!(request.placement.state, PlacementState::Waiting { .. }) {
                continue;
            }
            request.passed.retain(|_, until| *until > now);
            let passed: HashSet<HostId> = request.passed.keys().cloned().collect();
            let work = Work {
                project_id: Some(&request.spec.project_id),
                provider: Some(&request.spec.provider),
                needs: &request.spec.needs,
                person: Some(&request.placement.person_id),
                carries: Carries {
                    images: !request.spec.images.is_empty(),
                    files: !request.spec.files.is_empty(),
                },
            };
            match self.schedules.place_for(Machines::Usable, work, &passed) {
                Ok(host) => {
                    let start = PlacedSessionStart {
                        placement_id: request.placement.placement_id.clone(),
                        person_id: request.placement.person_id.clone(),
                        spec: request.spec.clone(),
                    };
                    if self
                        .schedules
                        .send_to(&host, HubMessage::StartPlacedSession(start))
                    {
                        info!(placement_id = %request.placement.placement_id, host_id = %host, "session placed on a host");
                        let bytes = sending.entry(host.clone()).or_default();
                        *bytes += attached(&request.spec);
                        request.answer_by = Some(now + answer_within(*bytes));
                        request.sent_to.insert(host.clone());
                        request.placement.state = PlacementState::Starting { host_id: host };
                    }
                }
                Err((reason, message)) => {
                    request.placement.state = PlacementState::Waiting { reason, message };
                }
            }
        }
        let listed = requests.iter().map(|r| r.placement.clone()).collect();
        drop(requests);
        self.fanout.placements(listed);
    }

    /// `host`'s answer to a placed session it was sent. One it started counts however late it
    /// says so, unless another host was first: it runs, so the request goes to no other.
    pub(crate) fn started(&self, host: &HostId, result: PlacedSessionResult) {
        let now = Instant::now();
        let mut requests = self.lock();
        let Some(request) = requests.iter_mut().find(|request| {
            request.placement.placement_id == result.placement_id
                && match (&request.placement.state, &result.outcome) {
                    (PlacementState::Placed { .. }, _) => false,
                    (_, PlacedSessionOutcome::Started { .. }) => request.sent_to.contains(host),
                    (PlacementState::Starting { host_id }, _) => host_id == host,
                    _ => false,
                }
        }) else {
            info!(placement_id = %result.placement_id, host_id = %host, "a host answered a placed session not its own");
            return;
        };
        match result.outcome {
            PlacedSessionOutcome::Started { session_id } => {
                info!(placement_id = %result.placement_id, host_id = %host, %session_id, "placed session started");
                request.placement.state = PlacementState::Placed {
                    host_id: host.clone(),
                    session_id,
                };
                request.answer_by = None;
                request.placed_at = Some(now);
                // The host has them now; the request stays listed without them.
                request.spec.images = Vec::new();
                request.spec.files = Vec::new();
            }
            PlacedSessionOutcome::Refused { message } => {
                info!(placement_id = %result.placement_id, host_id = %host, %message, "a host refused a placed session");
                request.pass_over(host.clone(), now);
                request.placement.state = PlacementState::Waiting {
                    reason: WaitReason::Refused,
                    message,
                };
            }
        }
        drop(requests);
        self.wake.notify_one();
    }

    /// Answers a placement command from `by`, whom [`crate::auth::authorize`] let through.
    pub(crate) fn command(
        &self,
        by: &UserId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        match command {
            CommandBody::PlaceSession { spec } => self.place(by, spec),
            CommandBody::ListPlacements => Ok(CommandResult::Placements {
                placements: self.lock().iter().map(|r| r.placement.clone()).collect(),
            }),
            CommandBody::CancelPlacement { placement_id } => self.cancel(by, &placement_id),
            _ => Err(error(
                ErrorCode::BadRequest,
                "not a placement command".into(),
            )),
        }
    }

    /// Takes `by`'s request for a session on the best machine and places it at once if a host
    /// fits; the request as it then stands.
    fn place(&self, by: &UserId, spec: PlacementSpec) -> Result<CommandResult, ErrorInfo> {
        if spec
            .prompt
            .as_deref()
            .is_some_and(|prompt| prompt.trim().is_empty())
        {
            return Err(error(
                ErrorCode::BadRequest,
                "a session's first prompt has some text, or is left out".into(),
            ));
        }
        attachments::validate(&spec.images, &spec.files)?;
        let person_id = self.person(by)?;
        let placement = Placement {
            placement_id: PlacementId::new(ulid::Ulid::generate().to_string()),
            person_id,
            project_id: spec.project_id.clone(),
            provider: spec.provider.clone(),
            needs: spec.needs.clone(),
            requested_at: Timestamp::now(),
            state: PlacementState::Waiting {
                reason: WaitReason::NoMachine,
                message: "looking for a machine".into(),
            },
        };
        let placement_id = placement.placement_id.clone();
        info!(%placement_id, project_id = %spec.project_id, "a person asked for a session on the best machine");
        {
            let mut requests = self.lock();
            let held: u64 = requests.iter().map(|request| attached(&request.spec)).sum();
            let asked = attached(&spec);
            if asked > 0 && held + asked > MAX_HELD {
                return Err(error(
                    ErrorCode::Unavailable,
                    "the hub holds too many images and files for sessions still waiting for a \
                     machine; try again once they start, or pick a machine"
                        .into(),
                ));
            }
            requests.push(Request {
                placement,
                spec,
                answer_by: None,
                passed: HashMap::new(),
                sent_to: HashSet::new(),
                placed_at: None,
            });
        }
        self.dispatch();
        let placement = self
            .lock()
            .iter()
            .find(|r| r.placement.placement_id == placement_id)
            .map(|r| r.placement.clone())
            .ok_or_else(|| error(ErrorCode::Internal, "the request went away".into()))?;
        Ok(CommandResult::Placement { placement })
    }

    /// Stops waiting for a machine for `placement_id`: `by`'s own, or anyone's for an owner.
    fn cancel(&self, by: &UserId, placement_id: &PlacementId) -> Result<CommandResult, ErrorInfo> {
        let owner = self.auth.role(by) == Some(Role::Owner);
        let person = self.auth.person_of(by);
        let mut requests = self.lock();
        let before = requests.len();
        requests.retain(|request| {
            let mine = owner || person.as_ref() == Some(&request.placement.person_id);
            !(request.placement.placement_id == *placement_id
                && mine
                && matches!(request.placement.state, PlacementState::Waiting { .. }))
        });
        if requests.len() == before {
            return Err(error(
                ErrorCode::NotFound,
                "no such request waiting for a machine".into(),
            ));
        }
        drop(requests);
        info!(%placement_id, "a request for a session on the best machine was cancelled");
        self.wake.notify_one();
        Ok(CommandResult::Applied)
    }

    /// The person `by` is; refused for a user that is no person.
    fn person(&self, by: &UserId) -> Result<PersonId, ErrorInfo> {
        self.auth.person_of(by).ok_or_else(|| {
            error(
                ErrorCode::Forbidden,
                "only a person on the hub creates sessions on its machines; sign in with your \
                 passkey"
                    .into(),
            )
        })
    }
}

impl Request {
    /// Passes `host` over for the request for [`PASSED_FOR`]; it waits again.
    fn pass_over(&mut self, host: HostId, now: Instant) {
        self.passed.insert(host, now + PASSED_FOR);
        self.answer_by = None;
        self.placement.state = PlacementState::Waiting {
            reason: WaitReason::Refused,
            message: "the machine picked did not start it; trying another".into(),
        };
    }
}

/// How long a host has to answer a request that comes with `bytes` of images and files, those
/// of the requests sent to it before included: a third more on the wire, as base64.
fn answer_within(bytes: u64) -> Duration {
    OFFER_TIMEOUT + Duration::from_secs(bytes * 4 / 3 / UPLOAD_RATE)
}

/// The bytes of the images and files of `spec`.
fn attached(spec: &PlacementSpec) -> u64 {
    let images = spec.images.iter().map(|image| image.data.0.len() as u64);
    let files = spec.files.iter().map(|file| file.data.0.len() as u64);
    images.chain(files).sum()
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}
