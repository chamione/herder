//! The fleet view the hub gives clients: every replicated session of every host, read-only.
//!
//! Clients pair with the hub and connect to it as to a daemon, on the port hosts replicate
//! to. They get the session list, and replay and follow each session's journal as its host
//! replicates it, the host list with each host's liveness, which the hub tells from its
//! replication connection ([`Presence`]), and the hub's status: what it holds of each host
//! and how far behind it is, at most every [`STATUS_INTERVAL`]. `get_attachment` answers from
//! the images hosts replicated; every other command on a session is refused as `read_only`: a
//! session is driven on its host, which the error names.
//!
//! Owners link hosts to the hub from a client: `pair_hub_host` mints a host-only code, as
//! `herder pair --host` does, for the client to hand the host with `link_hub`, and
//! `revoke_hub_host` unpairs the devices a host replicates from once it stops backing up. No
//! host reads the hub.
//!
//! The skill library is the hub's own ([`super::skill_library`]): owners change it here, and
//! every host linked to the hub gets it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use herder_protocol::{
    Account, AttachmentId, Batch, CommandBody, CommandId, CommandResult, DeviceId, ErrorCode,
    ErrorInfo, Event, EventBody, FleetHost, HostId, HostUsage, HubVolume, IMAGE_NOT_BACKED_UP,
    RemoteAccess, Role, Seq, SessionHead, SessionId, Timestamp, UsagePeriod, UserId,
    WireGuardEnrollment,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::relay::Relays;
use super::secrets::{self, SecretsKey};
use super::{HubStore, blocking};
use crate::auth::{Auth, PAIRING_TTL};
use crate::fanout::Fanout;
use crate::session::EventSink;
use crate::ws::Backend;

/// The hub's sessions as the client server sees them.
#[derive(Clone)]
pub(crate) struct Fleet {
    store: Arc<Mutex<HubStore>>,
    fanout: Arc<Fanout>,
    /// Pairs hosts and revokes them, for owners.
    auth: Arc<Auth>,
    presence: Arc<Presence>,
    /// Which hosts take relayed connections now.
    relays: Arc<Relays>,
    /// The session list clients got last.
    listed: Arc<tokio::sync::Mutex<Vec<SessionHead>>>,
    /// Held while the host list is read and sent, so an older one never follows a newer one.
    sending_hosts: Arc<tokio::sync::Mutex<()>>,
    /// Woken when what the hub holds changed, for [`Fleet::publish_status`].
    status_changed: Arc<Notify>,
    /// Encrypts secrets' values; without it, secret commands are refused.
    secrets_key: Option<Arc<SecretsKey>>,
    /// The CLIProxyAPI next to the hub, whose provider logins owners manage; set once.
    cliproxyapi: Arc<std::sync::OnceLock<super::cliproxyapi::Management>>,
    /// How the hub is reached from outside; set once, by [`super::serve`].
    remote_access: Arc<std::sync::OnceLock<Arc<super::remote_access::RemoteAccessHub>>>,
    /// The hub's web artifacts; set once, by [`super::serve`].
    web: Arc<std::sync::OnceLock<Arc<super::web_admin::WebAdmin>>>,
    /// The hub's scheduled jobs.
    schedules: Arc<super::schedules::Schedules>,
    /// The sessions people asked for on the best machine.
    placements: Arc<super::placements::Placements>,
    /// Each person's personal agent.
    agents: Arc<super::personal_agents::PersonalAgents>,
    /// The hub's sign-ins to Basecamp and Jira.
    trackers: Arc<crate::trackers::auth::Trackers>,
    /// The Basecamp and Jira tasks the hub runs.
    tasks: Arc<super::tasks::Tasks>,
    /// The skill library every linked machine has.
    skills: Arc<super::skill_library::SkillLibrary>,
}

/// How often at most clients get the hub's status.
pub(crate) const STATUS_INTERVAL: Duration = Duration::from_secs(2);

impl Fleet {
    pub(crate) fn new(
        store: Arc<Mutex<HubStore>>,
        fanout: Arc<Fanout>,
        auth: Arc<Auth>,
        secrets_key: Option<Arc<SecretsKey>>,
        relays: Arc<Relays>,
        schedules: Arc<super::schedules::Schedules>,
        placements: Arc<super::placements::Placements>,
    ) -> Self {
        let agents = Arc::new(super::personal_agents::PersonalAgents::new(
            Arc::clone(&schedules),
            Arc::clone(&auth),
            Arc::clone(&store),
        ));
        let trackers = Arc::new(crate::trackers::auth::Trackers::new(
            Arc::clone(&store),
            secrets_key.clone(),
        ));
        let tasks = Arc::new(super::tasks::Tasks::new(
            Arc::clone(&store),
            Arc::clone(&schedules),
            Arc::clone(&trackers),
        ));
        let skills = Arc::new(super::skill_library::SkillLibrary::new(
            Arc::clone(&store),
            Arc::clone(&fanout),
        ));
        Self {
            skills,
            store,
            fanout,
            auth,
            presence: Arc::default(),
            relays,
            listed: Arc::default(),
            sending_hosts: Arc::default(),
            status_changed: Arc::default(),
            secrets_key,
            cliproxyapi: Arc::default(),
            remote_access: Arc::default(),
            web: Arc::default(),
            schedules,
            placements,
            agents,
            trackers,
            tasks,
        }
    }

    /// The hub's sign-ins to Basecamp and Jira.
    pub(crate) fn trackers(&self) -> &Arc<crate::trackers::auth::Trackers> {
        &self.trackers
    }

    /// The skill library every linked machine has.
    pub(crate) fn skills(&self) -> &Arc<super::skill_library::SkillLibrary> {
        &self.skills
    }

    /// Each person's personal agent.
    pub(crate) fn agents(&self) -> &Arc<super::personal_agents::PersonalAgents> {
        &self.agents
    }

    /// The Basecamp and Jira tasks the hub runs.
    pub(crate) fn tasks(&self) -> &Arc<super::tasks::Tasks> {
        &self.tasks
    }

    /// Enrolls `public_key`, a WireGuard public key in base64, as device `device`'s with the
    /// hub's WireGuard, replacing any it enrolled before; what the device reaches the hub
    /// with. Refused with `unsupported` while the WireGuard is off, `bad_request` for a key
    /// that is not one.
    pub(crate) async fn enroll_wireguard(
        &self,
        device: &DeviceId,
        public_key: &str,
    ) -> Result<WireGuardEnrollment, ErrorInfo> {
        let off = || {
            error(
                ErrorCode::Unsupported,
                "herder's WireGuard is off on this hub: its owner turns it on in the Hub tab's \
                 Remote access"
                    .into(),
            )
        };
        let wireguard = self.remote_access.get().ok_or_else(off)?.wireguard();
        wireguard.settings().await.ok_or_else(off)?;
        if public_key.parse::<herder_wireguard::Key>().is_err() {
            return Err(error(
                ErrorCode::BadRequest,
                "a WireGuard public key is 32 bytes in base64".into(),
            ));
        }
        let address = self.auth.enroll_wireguard(device, public_key)?;
        wireguard.enrollment(address).await.ok_or_else(off)
    }

    /// Applies a schedule command for `user_id`, whom it is authorized for: from their own
    /// client, or carried by one of their hosts.
    pub(super) async fn schedule_command(
        &self,
        user_id: &UserId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        match command {
            CommandBody::PlaceSession { .. }
            | CommandBody::ListPlacements
            | CommandBody::CancelPlacement { .. } => self.placements.command(user_id, command),
            command => self.schedules.command(user_id, command).await,
        }
    }

    /// Applies a personal agent command for `user_id`, whom it is authorized for: from their
    /// own client, or carried by one of their hosts for their agent.
    pub(super) async fn personal_agent_command(
        &self,
        user_id: &UserId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let put = match &command {
            CommandBody::PutLedgerEntry { entry, .. } => entry
                .session
                .as_ref()
                .map(|session| session.session_id.clone()),
            _ => None,
        };
        let enabled = match &command {
            CommandBody::SetPersonalAgentEnabled { enabled } => Some(*enabled),
            _ => None,
        };
        let mut result = super::personal_agent::command(&self.store, user_id, command).await;
        if let (Ok(_), Some(session), Some(person)) = (&result, put, self.auth.person_of(user_id)) {
            self.agents.ledger_put(&person, &session).await;
        }
        if let (Ok(_), Some(enabled)) = (&result, enabled) {
            self.agents.set_enabled(enabled);
        }
        if let Ok(CommandResult::PersonalAgent { agent }) = &mut result
            && let Some(person) = self.auth.person_of(user_id)
        {
            (agent.session, agent.waiting) = self.agents.agent_of(&person);
        }
        result
    }

    /// Answers web artifact commands with `web`; once.
    pub(crate) fn use_web(&self, web: Arc<super::web_admin::WebAdmin>) {
        let _ = self.web.set(web);
    }

    /// The hub's web artifacts, once the hub set them up.
    fn web(&self) -> Result<&super::web_admin::WebAdmin, ErrorInfo> {
        self.web.get().map(AsRef::as_ref).ok_or_else(|| {
            error(
                ErrorCode::Unsupported,
                "this hub has no web artifacts".into(),
            )
        })
    }

    /// Answers remote access commands with `remote_access`; once.
    pub(crate) fn use_remote_access(
        &self,
        remote_access: Arc<super::remote_access::RemoteAccessHub>,
    ) {
        let _ = self.remote_access.set(remote_access);
    }

    /// Answers owners' provider login commands through `management`; once.
    pub(crate) fn use_cliproxyapi(&self, management: super::cliproxyapi::Management) {
        let _ = self.cliproxyapi.set(management);
    }

    pub(crate) fn presence(&self) -> &Presence {
        &self.presence
    }

    /// Sends the events of `batch`, just stored, to the session's subscribers; each client
    /// skips the ones it has.
    pub(crate) fn publish(&self, batch: &Batch) {
        for record in &batch.events {
            let event = record.to_event(batch.session_id.clone());
            // Bodies from a newer build cannot be sent, as on replay.
            if !matches!(event.body, EventBody::Unknown) {
                self.fanout.event(&event);
            }
        }
    }

    /// Sends clients the hub's status whenever what it holds changed, at most every
    /// [`STATUS_INTERVAL`], until `shutdown`; the first one at once.
    pub(crate) async fn publish_status(&self, shutdown: CancellationToken) {
        self.status_changed.notify_one();
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.status_changed.notified() => {}
            }
            match blocking(&self.store, |store| store.status()).await {
                Ok(mut status) => {
                    for host in &mut status.hosts {
                        host.lag_ms = self.presence.lag_ms(&host.host_id);
                    }
                    self.fanout.hub_status(status);
                }
                Err(err) => warn!("cannot read the hub's status: {err:#}"),
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(STATUS_INTERVAL) => {}
            }
        }
    }

    /// A short turn can start and finish between two coalesced refreshes. Include the
    /// durable head even when the status returned to idle, so clients can hand it off.
    pub(crate) async fn refresh(&self) {
        self.status_changed.notify_one();
        // Held while reading, so a slower refresh never sends an older list after a newer one.
        let mut listed = self.listed.lock().await;
        let heads = match self.heads().await {
            Ok(heads) => heads,
            Err(err) => return warn!("cannot list the fleet: {err:#}"),
        };
        if *listed != heads {
            self.fanout.sessions_changed(&heads);
            *listed = heads;
        }
    }

    /// Sends clients the host list with each host's liveness and usage now; the hub's status
    /// follows.
    pub(crate) async fn refresh_hosts(&self) {
        self.status_changed.notify_one();
        let _sending = self.sending_hosts.lock().await;
        let hosts = match blocking(&self.store, |store| store.hosts()).await {
            Ok(hosts) => hosts,
            Err(err) => return warn!("cannot list the hosts: {err:#}"),
        };
        let hosts = hosts
            .into_iter()
            .map(|host| {
                let card = self.presence.card(&host.host_id);
                FleetHost {
                    online: self.presence.online(&host.host_id),
                    last_seen: self
                        .presence
                        .last_heard(&host.host_id)
                        .unwrap_or(host.seen_at),
                    usage: Some(HostUsage {
                        sessions: host.sessions,
                        attachment_bytes: host.attachment_bytes,
                        attachments_cap: host.attachments_cap,
                    }),
                    relay: self.presence.online(&host.host_id) && self.relays.takes(&host.host_id),
                    fingerprint: card.as_ref().map(|(fingerprint, _)| fingerprint.clone()),
                    addresses: card.map(|(_, addresses)| addresses).unwrap_or_default(),
                    host_id: host.host_id,
                    host_name: host.host_name,
                }
            })
            .collect();
        self.fanout.hosts_changed(hosts);
    }

    /// The bytes of the image `attachment_id` of `session_id`, from the copy of the host that
    /// has the session now.
    /// What each hub login was used for over `period`, from the journals the hub holds.
    async fn hub_usage(&self, period: UsagePeriod) -> Result<CommandResult, ErrorInfo> {
        let since = period.start(Timestamp::now());
        match blocking(&self.store, move |store| store.hub_usage(since)).await {
            Ok((totals, failovers)) => Ok(CommandResult::HubUsage {
                period,
                since,
                totals,
                failovers,
            }),
            Err(err) => {
                warn!("cannot add the hub logins' usage up: {err:#}");
                Err(error(
                    ErrorCode::Internal,
                    "cannot read the hub database".into(),
                ))
            }
        }
    }

    async fn attachment(
        &self,
        session_id: SessionId,
        attachment_id: AttachmentId,
        preview: bool,
    ) -> Result<CommandResult, ErrorInfo> {
        let found = {
            let (session_id, attachment_id) = (session_id.clone(), attachment_id.clone());
            blocking(&self.store, move |store| {
                let Some(host) = store.host_of(&session_id)? else {
                    return Ok(None);
                };
                let Some(image) = store.attachment(&host, &session_id, &attachment_id)? else {
                    return Ok(None);
                };
                let name = match preview {
                    true => store.artifact_name(&host, &session_id, &attachment_id)?,
                    false => None,
                };
                Ok(Some((image, name)))
            })
            .await
        };
        match found {
            Ok(Some((image, name))) => {
                super::preview::answer(image.media_type, image.data, name).await
            }
            Ok(None) => Err(error(
                ErrorCode::NotFound,
                format!(
                    "{IMAGE_NOT_BACKED_UP}: the hub holds no image {attachment_id} of \
                     session {session_id}"
                ),
            )),
            Err(err) => {
                warn!("cannot read an image: {err:#}");
                Err(error(
                    ErrorCode::Internal,
                    "cannot read the hub database".into(),
                ))
            }
        }
    }

    /// A one-time code that pairs the host named `host_name` to replicate here and only that.
    fn pair_host(&self, host_name: &str) -> Result<CommandResult, ErrorInfo> {
        let pairing = self
            .auth
            .mint_host(host_name, PAIRING_TTL)
            .map_err(|err| error(ErrorCode::BadRequest, format!("{err:#}")))?;
        Ok(CommandResult::HostPairing {
            code: pairing.code,
            expires_at: pairing.expires_at,
        })
    }

    /// Every device that ever replicated as `host_id`.
    async fn devices_of(&self, host_id: &HostId) -> Result<Vec<DeviceId>, ErrorInfo> {
        let host_id = host_id.clone();
        blocking(&self.store, move |store| store.devices_of(&host_id))
            .await
            .map_err(|err| {
                warn!("cannot look up a host's devices: {err:#}");
                error(ErrorCode::Internal, "cannot read the hub database".into())
            })
    }

    /// Unpairs every device that replicates as `host_id`, closing its connections.
    async fn revoke_host(&self, host_id: HostId) -> Result<CommandResult, ErrorInfo> {
        let devices = self.devices_of(&host_id).await?;
        let mut revoked = 0;
        for device in &devices {
            match self.auth.revoke(device) {
                Ok(true) => revoked += 1,
                Ok(false) => {}
                Err(err) => {
                    warn!(device_id = %device, "cannot revoke a host's device: {err:#}");
                    return Err(error(
                        ErrorCode::Internal,
                        "cannot save the paired devices".into(),
                    ));
                }
            }
        }
        if revoked == 0 {
            return Err(error(
                ErrorCode::NotFound,
                format!("no paired device replicates as host {host_id}"),
            ));
        }
        Ok(CommandResult::Applied)
    }

    async fn heads(&self) -> anyhow::Result<Vec<SessionHead>> {
        blocking(&self.store, |store| store.fleet()).await
    }

    /// The refusal of a command on `session_id`, naming the host it belongs to.
    async fn read_only(&self, session_id: &SessionId) -> ErrorInfo {
        let found = {
            let session_id = session_id.clone();
            blocking(&self.store, move |store| {
                let Some(host) = store.host_of(&session_id)? else {
                    return Ok(None);
                };
                let record = store.hosts()?.into_iter().find(|h| h.host_id == host);
                Ok(Some((host, record)))
            })
            .await
        };
        let (host, record) = match found {
            Ok(Some(found)) => found,
            Ok(None) => {
                return error(
                    ErrorCode::NotFound,
                    format!("session {session_id} does not exist"),
                );
            }
            Err(err) => {
                warn!("cannot look up a session's host: {err:#}");
                return error(ErrorCode::Internal, "cannot read the hub database".into());
            }
        };
        let name = record.as_ref().map_or(host.as_str(), |r| &r.host_name);
        let liveness = if self.presence.online(&host) {
            "online".to_owned()
        } else {
            match self
                .presence
                .last_heard(&host)
                .or(record.as_ref().map(|r| r.seen_at))
            {
                Some(seen) => format!("offline, last seen {seen}"),
                None => "offline".to_owned(),
            }
        };
        error(
            ErrorCode::ReadOnly,
            format!(
                "session {session_id} is read-only on the hub; drive it on its host \
                 {name} ({host}), which is {liveness}"
            ),
        )
    }
}

impl Backend for Fleet {
    async fn sessions(&self) -> anyhow::Result<Vec<SessionHead>> {
        self.heads().await
    }

    async fn device_command(
        &self,
        identity: &crate::ws::Identity,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        let remote_access = self.remote_access.get();
        let enrolled = || self.auth.wireguard_of(&identity.device_id);
        match command {
            CommandBody::GetRemoteAccess => {
                let remote_access = match remote_access {
                    Some(remote_access) => {
                        let owner = identity.role == Role::Owner;
                        remote_access.get(owner, enrolled().is_some()).await
                    }
                    None => RemoteAccess::default(),
                };
                Ok(CommandResult::RemoteAccess {
                    remote_access: Box::new(remote_access),
                })
            }
            CommandBody::EnrollWireGuard { public_key } => {
                let enrollment = self
                    .enroll_wireguard(&identity.device_id, &public_key)
                    .await?;
                Ok(CommandResult::WireGuardEnrolled { enrollment })
            }
            CommandBody::GetSignInPass => {
                // A pass is for another device of the same person, or of an owner.
                if identity.person_id.is_none() && identity.role != Role::Owner {
                    return Err(error(
                        ErrorCode::Forbidden,
                        "only a person's device, or an owner's, shares the hub with another \
                         device"
                            .into(),
                    ));
                }
                // The relay's token is added where relay tokens are issued.
                let wireguard = match remote_access {
                    Some(remote_access) => remote_access.wireguard().pass().await,
                    None => None,
                };
                Ok(CommandResult::SignInPass {
                    pass: herder_protocol::SignInPass {
                        wireguard,
                        relay: None,
                    },
                })
            }
            CommandBody::UnenrollWireGuard => {
                self.auth.unenroll_wireguard(&identity.device_id)?;
                Ok(CommandResult::Applied)
            }
            CommandBody::RegisterPush { registration } => {
                self.auth
                    .set_push(&identity.device_id, Some(registration))?;
                Ok(CommandResult::Applied)
            }
            CommandBody::UnregisterPush => {
                self.auth.set_push(&identity.device_id, None)?;
                Ok(CommandResult::Applied)
            }
            _ => Err(error(
                ErrorCode::BadRequest,
                "not a command for this device".into(),
            )),
        }
    }

    fn accounts(&self) -> Vec<Account> {
        Vec::new()
    }

    fn refresh_usage(&self) {}

    async fn read_since(
        &self,
        session_id: &SessionId,
        after_seq: Seq,
        limit: usize,
    ) -> anyhow::Result<Vec<Event>> {
        let session_id = session_id.clone();
        blocking(&self.store, move |store| {
            let Some(host) = store.host_of(&session_id)? else {
                return Ok(Vec::new());
            };
            let records = store.records(&host, &session_id, after_seq, limit)?;
            Ok(records
                .iter()
                .map(|record| record.to_event(session_id.clone()))
                .collect())
        })
        .await
    }

    async fn command(
        &self,
        by: &UserId,
        _: &CommandId,
        command: CommandBody,
    ) -> Result<CommandResult, ErrorInfo> {
        match command {
            CommandBody::GetAttachment {
                session_id,
                attachment_id,
                preview,
            } => return self.attachment(session_id, attachment_id, preview).await,
            CommandBody::GetHubLink => {
                let volume = blocking(&self.store, |store| {
                    Ok(store.path().parent().and_then(volume))
                });
                return Ok(CommandResult::HubLink {
                    is_hub: true,
                    hub: None,
                    volume: volume.await.unwrap_or_default(),
                    local_hub: false,
                });
            }
            CommandBody::GetHubUsage { period } => return self.hub_usage(period).await,
            CommandBody::PairHubHost { host_name } => return self.pair_host(&host_name),
            CommandBody::RevokeHubHost { host_id } => return self.revoke_host(host_id).await,
            CommandBody::GetWebArtifacts => {
                return Ok(CommandResult::WebArtifacts {
                    web_artifacts: Box::new(self.web()?.get()),
                });
            }
            CommandBody::SetWebArtifacts { settings } => {
                return Ok(CommandResult::WebArtifacts {
                    web_artifacts: Box::new(self.web()?.set(*settings).await?),
                });
            }
            CommandBody::CheckWebArtifacts { settings } => {
                return Ok(CommandResult::WebArtifactsCheck {
                    check: self.web()?.check(*settings).await?,
                });
            }
            CommandBody::ListPublishedArtifacts => {
                return Ok(CommandResult::PublishedArtifacts {
                    artifacts: self.web()?.list().await?,
                });
            }
            CommandBody::UnpublishArtifact { artifact_id } => {
                self.web()?.unpublish(artifact_id).await?;
                return Ok(CommandResult::Applied);
            }
            CommandBody::SetRemoteAccess { settings } => {
                let Some(remote_access) = self.remote_access.get() else {
                    return Err(error(
                        ErrorCode::Unsupported,
                        "this hub sets up no remote access".into(),
                    ));
                };
                return Ok(CommandResult::RemoteAccess {
                    remote_access: Box::new(remote_access.set(*settings).await?),
                });
            }
            CommandBody::GetRelayToken => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "this hub's Cloudflare relay is not up".into(),
                ));
            }
            CommandBody::LinkHub { .. }
            | CommandBody::SetHubLink { .. }
            | CommandBody::UnlinkHub
            | CommandBody::InstallHub => {
                return Err(error(
                    ErrorCode::Unsupported,
                    "a hub links to no hub; link a host to it instead".into(),
                ));
            }
            CommandBody::CreateSecretSet { .. }
            | CommandBody::DeleteSecretSet { .. }
            | CommandBody::PutSecret { .. }
            | CommandBody::DeleteSecret { .. }
            | CommandBody::GrantSecretSet { .. }
            | CommandBody::RevokeSecretSet { .. }
            | CommandBody::ListSecrets
            | CommandBody::ListSecretAudit { .. } => {
                return secrets::command(&self.store, self.secrets_key.as_ref(), command).await;
            }
            CommandBody::AddSchedule { .. }
            | CommandBody::ListSchedules
            | CommandBody::GetSchedule { .. }
            | CommandBody::EditSchedule { .. }
            | CommandBody::PauseSchedule { .. }
            | CommandBody::RunSchedule { .. }
            | CommandBody::DeleteSchedule { .. }
            | CommandBody::GetScheduledJobs
            | CommandBody::SetScheduledJobs { .. }
            | CommandBody::PlaceSession { .. }
            | CommandBody::ListPlacements
            | CommandBody::CancelPlacement { .. } => {
                return self.schedule_command(by, command).await;
            }
            CommandBody::GetTrackerIntegration { .. }
            | CommandBody::SetTrackerIntegration { .. }
            | CommandBody::ConnectTracker { .. }
            | CommandBody::DisconnectTracker { .. } => {
                let Some(person) = self.auth.person_of(by) else {
                    return Err(error(
                        ErrorCode::Forbidden,
                        "tracker connections are a person's; this device signs in as nobody".into(),
                    ));
                };
                let public_url = self.web.get().and_then(|web| web.public_url());
                let set = matches!(command, CommandBody::SetTrackerIntegration { .. });
                let result = self.trackers.command(person, command, public_url).await;
                if set {
                    self.tasks.wake();
                }
                // The integration shows why the latest poll failed.
                return result.map(|result| self.tasks.with_poll_error(result));
            }
            CommandBody::GetTaskSettings { .. }
            | CommandBody::SetTaskSettings { .. }
            | CommandBody::ListTasks
            | CommandBody::ListTrackerProjects { .. }
            | CommandBody::StartTask { .. } => {
                return self.tasks.command(self.auth.person_of(by), command).await;
            }
            CommandBody::GetPersonalAgent
            | CommandBody::SetPersonalAgentName { .. }
            | CommandBody::SetPersonalAgentDefaults { .. }
            | CommandBody::SetPersonalAgentEnabled { .. }
            | CommandBody::ListLedger
            | CommandBody::PutLedgerEntry { .. }
            | CommandBody::DeleteLedgerEntry { .. }
            | CommandBody::GetPersonalMemory
            | CommandBody::SetPersonalFact { .. }
            | CommandBody::DeletePersonalFact { .. } => {
                return self.personal_agent_command(by, command).await;
            }
            CommandBody::PutSkill { .. }
            | CommandBody::DeleteSkill { .. }
            | CommandBody::ImportSkill { .. }
            | CommandBody::SetSkillEnabled { .. } => return self.skills.command(command).await,
            CommandBody::ListProviderLogins
            | CommandBody::StartProviderLogin { .. }
            | CommandBody::CompleteProviderLogin { .. }
            | CommandBody::CancelProviderLogin { .. }
            | CommandBody::SetProviderLogin { .. }
            | CommandBody::RemoveProviderLogin { .. } => {
                let Some(management) = self.cliproxyapi.get().cloned() else {
                    return Err(error(
                        ErrorCode::Unsupported,
                        "this hub runs no CLIProxyAPI: set `cliproxyapi` in its `[hub]` \
                         table (see deploy/README.md)"
                            .into(),
                    ));
                };
                return tokio::task::spawn_blocking(move || {
                    super::cliproxyapi::command(&management, command)
                })
                .await
                .unwrap_or_else(|_| {
                    Err(error(
                        ErrorCode::Internal,
                        "the CLIProxyAPI command panicked".into(),
                    ))
                });
            }
            _ => {}
        }
        match target(&command) {
            Some(session_id) => Err(self.read_only(session_id).await),
            None => Err(error(
                ErrorCode::Unsupported,
                "the hub runs no sessions; do this on a host".into(),
            )),
        }
    }

    async fn replicated(&self) -> anyhow::Result<Vec<DeviceId>> {
        blocking(&self.store, |store| store.host_devices()).await
    }

    async fn worktree(&self, session_id: &SessionId) -> Result<PathBuf, ErrorInfo> {
        Err(self.read_only(session_id).await)
    }
}

/// The session a command acts on, if it acts on one.
fn target(command: &CommandBody) -> Option<&SessionId> {
    match command {
        CommandBody::ArchiveSession { session_id, .. }
        | CommandBody::UnarchiveSession { session_id }
        | CommandBody::PromoteSession { session_id }
        | CommandBody::SendPrompt { session_id, .. }
        | CommandBody::GetAttachment { session_id, .. }
        | CommandBody::GetLatestEvents { session_id }
        | CommandBody::Interrupt { session_id }
        | CommandBody::RemoveQueued { session_id, .. }
        | CommandBody::MoveQueued { session_id, .. }
        | CommandBody::SendQueuedNow { session_id, .. }
        | CommandBody::MergeQueued { session_id, .. }
        | CommandBody::SetModel { session_id, .. }
        | CommandBody::SetPermissionMode { session_id, .. }
        | CommandBody::AnswerApproval { session_id, .. }
        | CommandBody::AnswerQuestion { session_id, .. }
        | CommandBody::GetSecretToStore { session_id, .. }
        | CommandBody::ConfirmSecretStored { session_id, .. }
        | CommandBody::SwitchAccount { session_id, .. }
        | CommandBody::SwitchProvider { session_id, .. }
        | CommandBody::RenameSession { session_id, .. }
        | CommandBody::RetitleSession { session_id }
        | CommandBody::LinkPr { session_id, .. }
        | CommandBody::UnlinkPr { session_id, .. }
        | CommandBody::ComposeDown { session_id, .. }
        | CommandBody::OpenTerminal { session_id, .. } => Some(session_id),
        CommandBody::CreateSession { .. }
        | CommandBody::ShowSessions { .. }
        | CommandBody::ForkSession { .. }
        | CommandBody::UploadHistory { .. }
        | CommandBody::ListDirectory { .. }
        | CommandBody::AddProject { .. }
        | CommandBody::CloneProject { .. }
        | CommandBody::InstallDeveloperTools
        | CommandBody::SetProjectSettings { .. }
        | CommandBody::RemoveProject { .. }
        | CommandBody::SetProjectIcon { .. }
        | CommandBody::GetProjectIcon { .. }
        | CommandBody::GetHubLink
        | CommandBody::GetRemoteAccess
        | CommandBody::SetRemoteAccess { .. }
        | CommandBody::GetWebArtifacts
        | CommandBody::SetWebArtifacts { .. }
        | CommandBody::CheckWebArtifacts { .. }
        | CommandBody::ListPublishedArtifacts
        | CommandBody::UnpublishArtifact { .. }
        | CommandBody::EnrollWireGuard { .. }
        | CommandBody::UnenrollWireGuard
        | CommandBody::GetRelayToken
        | CommandBody::GetSignInPass
        | CommandBody::RegisterPush { .. }
        | CommandBody::UnregisterPush
        | CommandBody::GetUsageSummary { .. }
        | CommandBody::GetHubUsage { .. }
        | CommandBody::LinkHub { .. }
        | CommandBody::SetHubLink { .. }
        | CommandBody::UnlinkHub
        | CommandBody::InstallHub
        | CommandBody::PairHubHost { .. }
        | CommandBody::RevokeHubHost { .. }
        | CommandBody::CreateSecretSet { .. }
        | CommandBody::DeleteSecretSet { .. }
        | CommandBody::PutSecret { .. }
        | CommandBody::DeleteSecret { .. }
        | CommandBody::GrantSecretSet { .. }
        | CommandBody::RevokeSecretSet { .. }
        | CommandBody::ListSecrets
        | CommandBody::ListSecretAudit { .. }
        | CommandBody::AddSchedule { .. }
        | CommandBody::ListSchedules
        | CommandBody::GetSchedule { .. }
        | CommandBody::EditSchedule { .. }
        | CommandBody::PauseSchedule { .. }
        | CommandBody::RunSchedule { .. }
        | CommandBody::DeleteSchedule { .. }
        | CommandBody::GetScheduledJobs
        | CommandBody::SetScheduledJobs { .. }
        | CommandBody::GetTrackerIntegration { .. }
        | CommandBody::SetTrackerIntegration { .. }
        | CommandBody::ConnectTracker { .. }
        | CommandBody::DisconnectTracker { .. }
        | CommandBody::ListTrackerProjects { .. }
        | CommandBody::GetTaskSettings { .. }
        | CommandBody::SetTaskSettings { .. }
        | CommandBody::ListTasks
        | CommandBody::StartTask { .. }
        | CommandBody::GetPersonalAgent
        | CommandBody::SetPersonalAgentName { .. }
        | CommandBody::SetPersonalAgentDefaults { .. }
        | CommandBody::SetPersonalAgentEnabled { .. }
        | CommandBody::ListLedger
        | CommandBody::PutLedgerEntry { .. }
        | CommandBody::DeleteLedgerEntry { .. }
        | CommandBody::GetPersonalMemory
        | CommandBody::SetPersonalFact { .. }
        | CommandBody::DeletePersonalFact { .. }
        | CommandBody::PlaceSession { .. }
        | CommandBody::ListPlacements
        | CommandBody::CancelPlacement { .. }
        | CommandBody::ListProviderLogins
        | CommandBody::StartProviderLogin { .. }
        | CommandBody::CompleteProviderLogin { .. }
        | CommandBody::CancelProviderLogin { .. }
        | CommandBody::SetProviderLogin { .. }
        | CommandBody::RemoveProviderLogin { .. }
        | CommandBody::RevokeDevice { .. }
        | CommandBody::PasskeyChallenge
        | CommandBody::ListPeople
        | CommandBody::Invite { .. }
        | CommandBody::SetPersonRole { .. }
        | CommandBody::RevokePerson { .. }
        | CommandBody::InspectBrowserLogin { .. }
        | CommandBody::ApproveBrowserLogin { .. }
        | CommandBody::ListBrowserSessions
        | CommandBody::RevokeBrowserSession { .. }
        | CommandBody::ApproveLogin { .. }
        | CommandBody::TrustDevice { .. }
        | CommandBody::AddPasskey { .. }
        | CommandBody::RemovePasskey { .. }
        | CommandBody::ClaimUsers { .. }
        | CommandBody::DecideLeftover { .. }
        | CommandBody::MergePerson { .. }
        | CommandBody::ApproveAction { .. }
        | CommandBody::RefuseAction { .. }
        | CommandBody::SetAccountSettings { .. }
        | CommandBody::AddEndpointAccount { .. }
        | CommandBody::SetResourceLimits { .. }
        | CommandBody::GetSettings
        | CommandBody::GetHubWork
        | CommandBody::SetHubWork { .. }
        | CommandBody::SetSettings { .. }
        | CommandBody::RestartDaemon
        | CommandBody::UpdateDaemon { .. }
        | CommandBody::PutSkill { .. }
        | CommandBody::DeleteSkill { .. }
        | CommandBody::ImportSkill { .. }
        | CommandBody::SetSkillEnabled { .. }
        | CommandBody::ListBots
        | CommandBody::PutBot { .. }
        | CommandBody::RemoveBot { .. }
        | CommandBody::GetBotStatus
        | CommandBody::GetBotMemory { .. }
        | CommandBody::SetBotFact { .. }
        | CommandBody::DeleteBotFact { .. }
        | CommandBody::ClearBotMemory { .. }
        | CommandBody::AddAccount { .. }
        | CommandBody::RemoveAccount { .. }
        | CommandBody::UseHubAccounts
        | CommandBody::InstallProvider { .. }
        | CommandBody::LogInAccount { .. }
        | CommandBody::AttachTerminal { .. }
        | CommandBody::DetachTerminal { .. }
        | CommandBody::CloseTerminal { .. }
        | CommandBody::ResizeTerminal { .. }
        | CommandBody::TerminalInput { .. } => None,
    }
}

/// The size and use of the volume `dir` is on; `None` when it cannot be read.
fn volume(dir: &Path) -> Option<HubVolume> {
    let stat = match nix::sys::statvfs::statvfs(dir) {
        Ok(stat) => stat,
        Err(err) => {
            warn!(dir = %dir.display(), "cannot read the hub's disk usage: {err}");
            return None;
        }
    };
    // Each is a `u64` on Linux under a libc alias, so the casts widen nothing.
    let block = stat.fragment_size() as u64;
    let total = (stat.blocks() as u64).saturating_mul(block);
    let free = (stat.blocks_free() as u64).saturating_mul(block);
    Some(HubVolume {
        total_bytes: total,
        used_bytes: total.saturating_sub(free),
    })
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}

/// Which hosts have a replication connection open, and when the others were last heard from
/// since the hub started.
#[derive(Debug, Default)]
pub(crate) struct Presence(Mutex<HashMap<HostId, Seen>>);

#[derive(Debug)]
struct Seen {
    /// Open connections; a reconnecting host briefly has two.
    connections: usize,
    /// When any of them last received a frame.
    at: Timestamp,
    /// The age of the newest event of the host's latest stored batch, when it was stored.
    lag: Option<Duration>,
    /// Its daemon's certificate fingerprint and addresses, as its latest hello said.
    card: Option<(String, Vec<String>)>,
}

impl Presence {
    /// Records a connection of `host`'s, whose hello named `card`: its daemon's certificate
    /// fingerprint and addresses, kept while it says them.
    pub(crate) fn connected(&self, host: &HostId, card: Option<(String, Vec<String>)>) {
        let mut hosts = self.lock();
        let seen = hosts.entry(host.clone()).or_insert(Seen {
            connections: 0,
            at: Timestamp::now(),
            lag: None,
            card: None,
        });
        seen.connections += 1;
        seen.at = Timestamp::now();
        if card.is_some() {
            seen.card = card;
        }
    }

    /// `host`'s daemon's certificate fingerprint and addresses, as its latest hello that
    /// named them said, since the hub started.
    pub(crate) fn card(&self, host: &HostId) -> Option<(String, Vec<String>)> {
        self.lock().get(host)?.card.clone()
    }

    pub(crate) fn heard(&self, host: &HostId) {
        if let Some(seen) = self.lock().get_mut(host) {
            seen.at = Timestamp::now();
        }
    }

    /// Records that a batch of `host`'s whose newest event happened `at` was stored now.
    pub(crate) fn stored(&self, host: &HostId, at: Timestamp) {
        if let Some(seen) = self.lock().get_mut(host) {
            // A host clock ahead of the hub's makes no lag.
            let lag = Timestamp::now().duration_since(at);
            seen.lag = Some(lag.try_into().unwrap_or(Duration::ZERO));
        }
    }

    /// The lag of `host`'s latest stored batch ([`Presence::stored`]), in milliseconds.
    pub(crate) fn lag_ms(&self, host: &HostId) -> Option<u64> {
        let lag = self.lock().get(host)?.lag?;
        Some(u64::try_from(lag.as_millis()).unwrap_or(u64::MAX))
    }

    /// Ends one of `host`'s connections; returns when it was last heard from.
    pub(crate) fn disconnected(&self, host: &HostId) -> Timestamp {
        let mut hosts = self.lock();
        match hosts.get_mut(host) {
            Some(seen) => {
                seen.connections = seen.connections.saturating_sub(1);
                seen.at
            }
            None => Timestamp::now(),
        }
    }

    /// Whether `host` has a replication connection open.
    pub(crate) fn online(&self, host: &HostId) -> bool {
        self.lock()
            .get(host)
            .is_some_and(|seen| seen.connections > 0)
    }

    /// Every host with a replication connection open.
    pub(crate) fn online_hosts(&self) -> Vec<HostId> {
        self.lock()
            .iter()
            .filter(|(_, seen)| seen.connections > 0)
            .map(|(host, _)| host.clone())
            .collect()
    }

    /// When `host` was last heard from, if since the hub started.
    pub(crate) fn last_heard(&self, host: &HostId) -> Option<Timestamp> {
        self.lock().get(host).map(|seen| seen.at)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<HostId, Seen>> {
        // Every update is a single field write, so a poisoned map is consistent.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
