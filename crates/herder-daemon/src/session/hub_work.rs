//! Work the hub hands this host: runs of the hub's scheduled jobs
//! (`docs/specs/scheduled-jobs.md`). The host tells the hub what it is and has (its facts),
//! takes the runs it is offered, unless its owner turned Run work from hub off, and runs each
//! in a new session on a fresh worktree of the job's project, as its first owner, in the
//! permission mode the hub asks capped by `[hub_work] max_permission`. It holds a lease on
//! each run it takes, which its hub connection renews, and reports the run's session started,
//! then done or failed.
//!
//! The runs are kept in memory only: a run a restart cut short loses its lease, and the hub
//! records it failed.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use herder_protocol::{
    Account, AccountHeadroom, CommandBody, CommandResult, HostFacts, HostMessage, PersonId,
    Provider, Role, RunId, RunOffer, RunUpdate, SessionStatus, Timestamp,
};
use tokio::sync::watch;
use tracing::{info, warn};

use super::SessionManager;
use crate::auth::Auth;
use crate::config::HubWorkConfig;
use crate::hub::schedules::cap_permission;

/// The runs the hub handed this host.
pub struct HubWork {
    auth: Arc<Auth>,
    config: HubWorkConfig,
    /// Whether Xcode is installed, as found when the daemon started.
    xcode: bool,
    runs: Mutex<HashMap<RunId, Held>>,
    /// Bumped whenever a run has news for the hub.
    changed: watch::Sender<u64>,
}

/// A run this host took.
struct Held {
    offer: RunOffer,
    /// Whether the hub leased it to this host; its session starts on the first lease.
    leased: bool,
    /// What the hub has not been told yet, oldest first.
    unsent: VecDeque<RunUpdate>,
    /// Whether its session ended, so it needs no lease.
    ended: bool,
}

impl HubWork {
    /// The hub work of a host whose owners are `auth`'s, as `config` allows it.
    pub fn new(auth: Arc<Auth>, config: HubWorkConfig) -> Self {
        Self {
            auth,
            config,
            xcode: has_xcode(),
            runs: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RunId, Held>> {
        // Every change is one insert or field write, so a poisoned map is consistent.
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes whenever a run has news for the hub.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// What this host is and has now, for the hub to place work by.
    pub(crate) async fn facts(&self, sessions: &SessionManager) -> HostFacts {
        let runs = sessions.providers();
        let accounts = sessions.accounts();
        let mut providers: Vec<Provider> = Vec::new();
        for account in &accounts {
            if runs.contains(&account.provider) && !providers.contains(&account.provider) {
                providers.push(account.provider.clone());
            }
        }
        let now = Timestamp::now();
        let running = match sessions.sessions().await {
            Ok(heads) => heads
                .iter()
                .filter(|head| {
                    matches!(
                        head.status,
                        SessionStatus::Running | SessionStatus::WaitingForCapacity
                    )
                })
                .count(),
            Err(err) => {
                warn!("cannot count the running sessions for the hub: {err:#}");
                0
            }
        };
        HostFacts {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            xcode: self.xcode,
            providers,
            accounts: accounts
                .iter()
                .map(|account| AccountHeadroom {
                    account_id: account.account_id.clone(),
                    provider: account.provider.clone(),
                    headroom: headroom(account, now),
                })
                .collect(),
            projects: sessions
                .project_list()
                .into_iter()
                .map(|project| project.project_id)
                .collect(),
            running_sessions: u32::try_from(running).unwrap_or(u32::MAX),
            owners: self.owners(),
            run_hub_work: self.config.run,
            max_permission: self.config.max_permission,
        }
    }

    /// This host's owners, the people whose hub may hand it work.
    fn owners(&self) -> Vec<PersonId> {
        self.auth
            .people()
            .into_iter()
            .filter(|person| person.role == Role::Owner)
            .map(|person| person.person_id)
            .collect()
    }

    /// Answers the hub's offer of a run: takes it, unless Run work from hub is off or this
    /// host cannot run it.
    pub(crate) fn offered(&self, sessions: &SessionManager, offer: RunOffer) -> HostMessage {
        let run_id = offer.run_id.clone();
        let refusal = if !self.config.run {
            Some("Run work from hub is off")
        } else if self.auth.owner().is_none() {
            Some("this host has no owner to run it as")
        } else if !sessions
            .project_list()
            .iter()
            .any(|project| project.project_id == offer.project_id)
        {
            Some("this host has no clone of the project")
        } else if offer.provider.as_ref().is_some_and(|provider| {
            !sessions
                .accounts()
                .iter()
                .any(|account| account.provider == *provider)
        }) {
            Some("this host has no account of the provider")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            info!(%run_id, "declined a run from the hub: {refusal}");
            return HostMessage::DeclineRun { run_id };
        }
        self.lock().entry(run_id.clone()).or_insert(Held {
            offer,
            leased: false,
            unsent: VecDeque::new(),
            ended: false,
        });
        HostMessage::AcceptRun { run_id }
    }

    /// The hub leased `run_id` to this host: its session starts on the first lease.
    pub(crate) fn leased(self: &Arc<Self>, sessions: &SessionManager, run_id: &RunId) {
        let offer = {
            let mut runs = self.lock();
            let Some(held) = runs.get_mut(run_id) else {
                return;
            };
            if std::mem::replace(&mut held.leased, true) {
                return;
            }
            held.offer.clone()
        };
        let (work, sessions) = (Arc::clone(self), sessions.clone());
        tokio::spawn(async move { sessions.run_offer(&work, offer).await });
    }

    /// The run is not this host's any more: it is forgotten. A session it started carries on
    /// as any other; one not started yet never starts.
    pub(crate) fn withdrawn(&self, run_id: &RunId) {
        if self.lock().remove(run_id).is_some() {
            info!(%run_id, "the hub took a run back");
        }
    }

    /// The runs whose leases need renewing: taken and not ended.
    pub(crate) fn held(&self) -> Vec<RunId> {
        self.lock()
            .iter()
            .filter(|(_, held)| !held.ended)
            .map(|(run_id, _)| run_id.clone())
            .collect()
    }

    /// Every update the hub has not been told, in order; a run that ended is forgotten once
    /// they are taken.
    pub(crate) fn outbox(&self) -> Vec<HostMessage> {
        let mut runs = self.lock();
        let mut messages = Vec::new();
        for (run_id, held) in runs.iter_mut() {
            messages.extend(held.unsent.drain(..).map(|update| HostMessage::RunUpdate {
                run_id: run_id.clone(),
                update,
            }));
        }
        runs.retain(|_, held| !held.ended);
        messages
    }

    /// Queues `update` of `run_id` for the hub, if the run is still this host's; whether it
    /// is.
    fn report(&self, run_id: &RunId, update: RunUpdate) -> bool {
        let mut runs = self.lock();
        let Some(held) = runs.get_mut(run_id) else {
            return false;
        };
        held.ended = matches!(update, RunUpdate::Done | RunUpdate::Failed { .. });
        held.unsent.push_back(update);
        drop(runs);
        self.changed.send_modify(|count| *count += 1);
        true
    }
}

impl SessionManager {
    /// Takes the hub's work as `work` says; once.
    pub fn run_hub_work(&self, work: Arc<HubWork>) -> anyhow::Result<()> {
        self.inner
            .hub_work
            .set(work)
            .map_err(|_| anyhow::anyhow!("hub work is taken already"))
    }

    /// This host's hub work; `None` when it takes none.
    pub(crate) fn hub_work(&self) -> Option<&Arc<HubWork>> {
        self.inner.hub_work.get()
    }

    /// Runs `offer` to the end of its session's first turn, reporting it to the hub.
    async fn run_offer(&self, work: &HubWork, offer: RunOffer) {
        let run_id = offer.run_id.clone();
        let update = match self.start_offer(work, &offer).await {
            Ok(()) => RunUpdate::Done,
            Err(message) => RunUpdate::Failed { message },
        };
        info!(%run_id, ?update, "a run from the hub ended");
        work.report(&run_id, update);
    }

    /// Starts the run's session and waits for its first turn to end; why it failed.
    async fn start_offer(&self, work: &HubWork, offer: &RunOffer) -> Result<(), String> {
        let by = work
            .auth
            .owner()
            .ok_or("this host has no owner to run it as")?;
        let created = self
            .handle(
                by.clone(),
                CommandBody::CreateSession {
                    repo: None,
                    project_id: Some(offer.project_id.clone()),
                    chat: false,
                    branch: None,
                    account_id: None,
                    provider: offer.provider.clone(),
                    model: offer.model.clone(),
                    permission_mode: Some(cap_permission(
                        offer.permission,
                        work.config.max_permission,
                    )),
                    failover_pin: None,
                },
            )
            .await
            .map_err(|err| err.message)?;
        let CommandResult::SessionCreated { session_id } = created else {
            return Err("the host created no session".into());
        };
        let started = RunUpdate::Started {
            session_id: session_id.clone(),
        };
        if !work.report(&offer.run_id, started) {
            // Taken back before the session started: it is left as it is.
            return Ok(());
        }
        let renamed = self
            .handle(
                by.clone(),
                CommandBody::RenameSession {
                    session_id: session_id.clone(),
                    title: offer.name.clone(),
                },
            )
            .await;
        if let Err(err) = renamed {
            warn!(%session_id, "cannot title a run's session after its job: {}", err.message);
        }
        self.handle(
            by,
            CommandBody::SendPrompt {
                session_id: session_id.clone(),
                text: offer.prompt.clone(),
                images: Vec::new(),
                files: Vec::new(),
            },
        )
        .await
        .map_err(|err| err.message)?;
        self.first_turn_end(&session_id).await.map(|_| ())
    }
}

/// Percent of `account`'s tightest usage window left at `now`: 0 while it needs logging in,
/// `None` before it reports any usage.
fn headroom(account: &Account, now: Timestamp) -> Option<u8> {
    if account.needs_login.is_some() {
        return Some(0);
    }
    let used = account
        .usage
        .iter()
        .filter(|window| window.resets_at.is_none_or(|at| at > now))
        .map(|window| window.used_percent)
        .reduce(f64::max)?;
    // Clamped to 0..=100 first, so the cast cannot truncate.
    Some((100.0 - used.clamp(0.0, 100.0)).floor() as u8)
}

/// Whether Xcode is installed: on macOS, the developer directory is inside an app, not only
/// the command line tools.
fn has_xcode() -> bool {
    cfg!(target_os = "macos")
        && std::process::Command::new("xcode-select")
            .arg("-p")
            .output()
            .is_ok_and(|output| {
                output.status.success() && String::from_utf8_lossy(&output.stdout).contains(".app/")
            })
}

#[cfg(test)]
mod tests {
    use herder_protocol::{AccountId, UsageWindow};

    use super::*;

    fn account(usage: &[(f64, Option<&str>)]) -> Account {
        Account {
            account_id: AccountId::new("main"),
            provider: Provider::Claude,
            label: "Main".into(),
            config_dir: None,
            endpoint: None,
            key_secret: None,
            email: None,
            usage: usage
                .iter()
                .map(|(used, resets)| UsageWindow {
                    window: "five_hour".into(),
                    used_percent: *used,
                    resets_at: resets.map(|at| at.parse().unwrap()),
                })
                .collect(),
            fallback: false,
            hub_login: None,
            hub_proxy: false,
            needs_login: None,
            provided_by_hub: None,
        }
    }

    #[test]
    fn headroom_is_what_the_tightest_window_has_left() {
        let now: Timestamp = "2027-01-15T12:00:00Z".parse().unwrap();
        assert_eq!(headroom(&account(&[]), now), None);
        assert_eq!(
            headroom(&account(&[(20.0, None), (75.5, None)]), now),
            Some(24)
        );
        assert_eq!(
            headroom(
                &account(&[(20.0, None), (90.0, Some("2027-01-15T11:00:00Z"))]),
                now
            ),
            Some(80),
            "a window that reset is not counted"
        );
        assert_eq!(headroom(&account(&[(120.0, None)]), now), Some(0));
        let limited = Account {
            needs_login: Some(now),
            ..account(&[])
        };
        assert_eq!(headroom(&limited, now), Some(0));
    }
}
