//! How the hub signs in to Basecamp and Jira (`docs/specs/trackers.md`, Decided in P42.2):
//! OAuth 2 through the hub owner's own OAuth apps, and Jira API tokens for the project
//! connection.
//!
//! Everything secret is a hub secret in the [`SECRET_SET`] set, which no host can be granted:
//! the owner's OAuth apps' client ids and secrets ([`client_id_name`], [`client_secret_name`]),
//! and each connection's tokens, which the hub writes under a name of its own
//! ([`tokens_name`]). A connection in the hub store names its tokens' secret and holds none.
//!
//! OAuth goes: `connect_tracker` answers with the tracker's authorize address, carrying a
//! random `state` bound to the tracker, the connection and the person, good for
//! [`STATE_TTL`] and once. The tracker sends the person's browser back to the hub's
//! [`CALLBACK_PATH`] on its public address; the hub exchanges the code, finds the account and
//! person it signed in as, keeps the tokens and records the connection.
//!
//! [`Trackers::credential`] is how the rest of the hub gets a connection's credential: it
//! refreshes OAuth tokens shortly before they expire. A refresh the tracker refuses marks the
//! connection's `error`, so it must be connected again.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use herder_protocol::{
    CommandBody, CommandResult, ConnectionMethod, ConnectionScope, ErrorCode, ErrorInfo, PersonId,
    SecretRef, SecretValue, Timestamp, Tracker, TrackerAuth, TrackerConnection, TrackerIntegration,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use super::{basecamp, jira};
use crate::hub::{HubStore, SecretsKey, TrackerLink};

/// The hub secret set holding everything the hub signs in to trackers with. No host can be
/// granted it, so its values never leave the hub.
pub const SECRET_SET: &str = "trackers";

/// Where on the hub's public address the trackers send the browser back after OAuth: the
/// callback the owner registers their OAuth apps with.
pub const CALLBACK_PATH: &str = "/trackers/callback";

/// How long an authorize address stays good.
pub const STATE_TTL: Duration = Duration::from_secs(10 * 60);

/// How long before an access token expires the hub refreshes it.
const REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);

/// Longest a call to a tracker's sign-in service may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Most bytes of a sign-in service's answer read.
const MAX_ANSWER_BYTES: u64 = 1 << 20;

/// The OAuth scopes herder asks Atlassian for: reading and writing issues, reading people,
/// and a refresh token.
const JIRA_SCOPES: &str = "read:jira-work write:jira-work read:jira-user offline_access";

/// The hub secret holding the client id of the owner's OAuth app for `tracker`, in
/// [`SECRET_SET`]: `BASECAMP_CLIENT_ID` or `JIRA_CLIENT_ID`.
pub fn client_id_name(tracker: Tracker) -> String {
    format!("{}_CLIENT_ID", tracker.as_str().to_ascii_uppercase())
}

/// The hub secret holding the client secret of the owner's OAuth app for `tracker`, in
/// [`SECRET_SET`]: `BASECAMP_CLIENT_SECRET` or `JIRA_CLIENT_SECRET`.
pub fn client_secret_name(tracker: Tracker) -> String {
    format!("{}_CLIENT_SECRET", tracker.as_str().to_ascii_uppercase())
}

/// The hub secret, in [`SECRET_SET`], the hub keeps a connection's tokens in:
/// `JIRA_PROJECT_TOKENS` for the project connection, and `JIRA_TOKENS_<hash of the person>`
/// for a person's own.
pub fn tokens_name(tracker: Tracker, scope: ConnectionScope, person: &PersonId) -> String {
    let tracker = tracker.as_str().to_ascii_uppercase();
    match scope {
        ConnectionScope::Project => format!("{tracker}_PROJECT_TOKENS"),
        ConnectionScope::Yours => {
            let digest = Sha256::digest(person.as_str().as_bytes());
            let hash: String = digest[..8].iter().map(|b| format!("{b:02X}")).collect();
            format!("{tracker}_TOKENS_{hash}")
        }
    }
}

/// Where the trackers' sign-in services and APIs are: the real ones but in tests.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// 37signals Launchpad, which signs in to Basecamp.
    pub launchpad: String,
    /// Basecamp's API, without the account id.
    pub basecamp_api: String,
    /// Atlassian's authorization server.
    pub atlassian_auth: String,
    /// Atlassian's API gateway.
    pub atlassian_api: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            launchpad: "https://launchpad.37signals.com".into(),
            basecamp_api: basecamp::BASE.into(),
            atlassian_auth: "https://auth.atlassian.com".into(),
            atlassian_api: jira::OAUTH_API.into(),
        }
    }
}

/// A connection's credential, as the Basecamp and Jira clients take it.
pub enum Credential {
    /// For [`basecamp::Client::new`]: the Basecamp account and an access token.
    Basecamp { account: u64, token: SecretValue },
    /// For [`jira::Jira::new`].
    Jira(jira::Auth),
}

/// Why there is no credential for a connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Nobody made the connection, or it was disconnected.
    #[error("{0} is not connected")]
    NotConnected(String),
    /// The connection no longer works and must be connected again; its `error` says why.
    #[error("{0}")]
    NeedsConnecting(String),
    /// The tracker's sign-in service could not be reached, or failed; tried again next time.
    #[error("{0}")]
    Unavailable(String),
}

/// A connection's tokens as the hub keeps them, in its secret. Never `Debug`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum Stored {
    Oauth {
        access_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_token: Option<String>,
        /// When the access token expires, in seconds since the Unix epoch.
        expires_at: u64,
        /// The Basecamp account id, or the Jira site's cloud id.
        place: String,
        /// The callback the tokens were issued for, which Basecamp's refresh names again.
        redirect_uri: String,
    },
    ApiToken {
        /// The Jira site's address, such as `https://example.atlassian.net`.
        site: String,
        email: String,
        token: String,
    },
}

/// An authorize address handed out and not used yet.
struct Pending {
    tracker: Tracker,
    scope: ConnectionScope,
    person: PersonId,
    redirect_uri: String,
    issued: Instant,
}

/// What the hub knows of a tracker account it signed in to.
struct Signed {
    stored: Stored,
    account_id: String,
    account_name: String,
    site: String,
}

/// The hub's sign-ins to the trackers.
pub struct Trackers {
    store: Arc<Mutex<HubStore>>,
    key: Option<Arc<SecretsKey>>,
    endpoints: Endpoints,
    agent: ureq::Agent,
    pending: Mutex<HashMap<String, Pending>>,
    /// Held across a refresh, so two never spend the same refresh token: Atlassian rotates
    /// them, and a second use of a spent one is refused.
    refreshing: Mutex<()>,
    random: SystemRandom,
}

impl Trackers {
    /// The sign-ins of the hub keeping its connections in `store` and its secrets under
    /// `key`; without a key, it connects nothing.
    pub fn new(store: Arc<Mutex<HubStore>>, key: Option<Arc<SecretsKey>>) -> Self {
        Self::with_endpoints(store, key, Endpoints::default())
    }

    /// [`Self::new`], signing in at `endpoints`.
    pub fn with_endpoints(
        store: Arc<Mutex<HubStore>>,
        key: Option<Arc<SecretsKey>>,
        endpoints: Endpoints,
    ) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            store,
            key,
            endpoints,
            agent,
            pending: Mutex::default(),
            refreshing: Mutex::default(),
            random: SystemRandom::new(),
        }
    }

    /// A currently valid credential for `tracker`'s project connection, or `person`'s own
    /// with [`ConnectionScope::Yours`], refreshing its OAuth tokens when they expire within
    /// a few minutes. A refresh the tracker refuses marks the connection's `error`. Blocking:
    /// call it on the blocking pool, as the clients' calls are.
    pub fn credential(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
    ) -> Result<Credential, Error> {
        let _refreshing = self
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let not_connected = || Error::NotConnected(connection_name(tracker, scope));
        let link = self
            .with_store(|store| store.tracker_link(tracker, scope, person))
            .map_err(Error::Unavailable)?
            .ok_or_else(not_connected)?;
        if let Some(error) = &link.error {
            return Err(Error::NeedsConnecting(error.clone()));
        }
        let Some(stored) = self.read_stored(&link.secret).map_err(Error::Unavailable)? else {
            let error = format!(
                "the hub no longer holds the tokens of {}; connect it again",
                connection_name(tracker, scope)
            );
            self.mark(&link, &error);
            return Err(Error::NeedsConnecting(error));
        };
        let stored = match stored {
            Stored::Oauth { expires_at, .. }
                if Duration::from_secs(expires_at.saturating_sub(unix_now())) <= REFRESH_MARGIN =>
            {
                match self.refresh(tracker, stored) {
                    Ok(stored) => {
                        self.write_stored(&link.secret, tracker, &stored)
                            .map_err(Error::Unavailable)?;
                        info!(tracker = tracker.as_str(), "tracker tokens refreshed");
                        stored
                    }
                    Err(Error::NeedsConnecting(why)) => {
                        let error = format!(
                            "{} refused to refresh herder's access ({why}); connect it again",
                            name(tracker)
                        );
                        self.mark(&link, &error);
                        return Err(Error::NeedsConnecting(error));
                    }
                    Err(error) => return Err(error),
                }
            }
            stored => stored,
        };
        credential_of(tracker, stored)
    }

    /// Answers a tracker command of `person`, whom it is authorized for, on a hub reached at
    /// `public_url`, or at no public address.
    pub async fn command(
        self: &Arc<Self>,
        person: PersonId,
        command: CommandBody,
        public_url: Option<url::Url>,
    ) -> Result<CommandResult, ErrorInfo> {
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || this.command_blocking(&person, command, public_url))
            .await
            .unwrap_or_else(|_| {
                Err(error(
                    ErrorCode::Internal,
                    "the tracker command panicked".into(),
                ))
            })
    }

    fn command_blocking(
        &self,
        person: &PersonId,
        command: CommandBody,
        public_url: Option<url::Url>,
    ) -> Result<CommandResult, ErrorInfo> {
        let tracker = match command {
            CommandBody::GetTrackerIntegration { tracker } => tracker,
            CommandBody::SetTrackerIntegration { tracker, enabled } => {
                let at = enabled.then(Timestamp::now);
                self.with_store(|store| {
                    if enabled && store.tracker_integration(tracker)?.is_some() {
                        return Ok(());
                    }
                    store.set_tracker_integration(tracker, at)
                })
                .map_err(internal)?;
                info!(
                    tracker = tracker.as_str(),
                    enabled, "tracker integration set"
                );
                tracker
            }
            CommandBody::ConnectTracker {
                tracker,
                scope,
                auth: TrackerAuth::Oauth,
            } => {
                let url = self.authorize(tracker, scope, person, public_url.as_ref())?;
                return Ok(CommandResult::TrackerAuthorize { url });
            }
            CommandBody::ConnectTracker {
                tracker,
                scope,
                auth:
                    TrackerAuth::ApiToken {
                        site,
                        email,
                        secret,
                    },
            } => {
                self.connect_api_token(tracker, scope, person, &site, &email, &secret)?;
                tracker
            }
            CommandBody::DisconnectTracker { tracker, scope } => {
                self.disconnect(tracker, scope, person)?;
                tracker
            }
            _ => {
                return Err(error(
                    ErrorCode::BadRequest,
                    "not a tracker connection command".into(),
                ));
            }
        };
        Ok(CommandResult::TrackerIntegration {
            integration: self.integration(tracker, person)?,
        })
    }

    /// `tracker`'s integration as `person` sees it.
    fn integration(
        &self,
        tracker: Tracker,
        person: &PersonId,
    ) -> Result<TrackerIntegration, ErrorInfo> {
        self.with_store(|store| {
            Ok(TrackerIntegration {
                tracker,
                enabled: store.tracker_integration(tracker)?.is_some(),
                project_connection: store
                    .tracker_link(tracker, ConnectionScope::Project, person)?
                    .map(connection),
                your_connection: store
                    .tracker_link(tracker, ConnectionScope::Yours, person)?
                    .map(connection),
                // The poller's latest error is P42.5's to show.
                error: None,
            })
        })
        .map_err(internal)
    }

    /// The address `person` signs in at to make `tracker`'s connection `scope`, through the
    /// owner's OAuth app, coming back to the hub at `public_url`.
    fn authorize(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
        public_url: Option<&url::Url>,
    ) -> Result<String, ErrorInfo> {
        let (client_id, _) = self.app(tracker)?;
        let Some(public_url) = public_url else {
            return Err(error(
                ErrorCode::Unsupported,
                format!(
                    "{} sends you back to the hub's public address, and this hub has none: \
                     turn on web artifacts with a public URL first",
                    name(tracker)
                ),
            ));
        };
        let redirect_uri = format!(
            "{}{CALLBACK_PATH}",
            public_url.as_str().trim_end_matches('/')
        );
        let state = self.random_state()?;
        let url = match tracker {
            Tracker::Basecamp => with_query(
                &format!("{}/authorization/new", self.endpoints.launchpad),
                &[
                    ("type", "web_server"),
                    ("client_id", client_id.expose()),
                    ("redirect_uri", &redirect_uri),
                    ("state", &state),
                ],
            ),
            Tracker::Jira => with_query(
                &format!("{}/authorize", self.endpoints.atlassian_auth),
                &[
                    ("audience", "api.atlassian.com"),
                    ("client_id", client_id.expose()),
                    ("scope", JIRA_SCOPES),
                    ("redirect_uri", &redirect_uri),
                    ("state", &state),
                    ("response_type", "code"),
                    ("prompt", "consent"),
                ],
            ),
        };
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|_, pending| pending.issued.elapsed() < STATE_TTL);
        pending.insert(
            state,
            Pending {
                tracker,
                scope,
                person: person.clone(),
                redirect_uri,
                issued: Instant::now(),
            },
        );
        Ok(url)
    }

    /// Takes the tracker's callback, `query` being its query string: exchanges the code,
    /// keeps the tokens and records the connection. The tracker it connected, or why not, for
    /// the page the browser shows. Blocking.
    pub fn callback(&self, query: &str) -> Result<Tracker, String> {
        let pairs: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let pending = pairs.get("state").and_then(|state| {
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(state)
        });
        let Some(pending) = pending.filter(|pending| pending.issued.elapsed() < STATE_TTL) else {
            return Err(
                "This sign-in link is unknown, used or expired. Connect again from \
                        herder."
                    .into(),
            );
        };
        let tracker = pending.tracker;
        if let Some(refused) = pairs.get("error") {
            let why = pairs.get("error_description").unwrap_or(refused);
            return Err(format!("{} did not connect: {why}", name(tracker)));
        }
        let Some(code) = pairs.get("code") else {
            return Err(format!("{} sent no code back.", name(tracker)));
        };
        let signed = match tracker {
            Tracker::Basecamp => self.basecamp_sign_in(code, &pending.redirect_uri),
            Tracker::Jira => self.jira_sign_in(code, &pending.redirect_uri),
        }
        .map_err(|why| {
            warn!(
                tracker = tracker.as_str(),
                "tracker OAuth callback failed: {why}"
            );
            format!("{} did not connect: {why}", name(tracker))
        })?;
        self.keep(
            tracker,
            pending.scope,
            &pending.person,
            ConnectionMethod::Oauth,
            signed,
        )
        .map_err(|error| error.message)?;
        Ok(tracker)
    }

    /// Exchanges a Basecamp `code` and finds the account and person it signed in as.
    fn basecamp_sign_in(&self, code: &str, redirect_uri: &str) -> Result<Signed, String> {
        let (client_id, client_secret) = self.app(Tracker::Basecamp).map_err(|e| e.message)?;
        let url = with_query(
            &format!("{}/authorization/token", self.endpoints.launchpad),
            &[
                ("type", "web_server"),
                ("client_id", client_id.expose()),
                ("client_secret", client_secret.expose()),
                ("redirect_uri", redirect_uri),
                ("code", code),
            ],
        );
        let tokens = self.post(&url, None).map_err(|(_, why)| why)?;
        let (access_token, refresh_token, expires_at) = token_fields(&tokens)?;
        let identity = self.get_json(
            &format!("{}/authorization.json", self.endpoints.launchpad),
            &access_token,
        )?;
        let account = identity["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|account| account["product"] == "bc3")
            .ok_or("this login has no Basecamp account")?;
        let account_id = account["id"]
            .as_u64()
            .ok_or("Launchpad answered an account without an id")?;
        let token = SecretValue::new(access_token.clone()).ok_or("Basecamp's token is empty")?;
        let me = basecamp::Client::at(&self.endpoints.basecamp_api, account_id, token)
            .me()
            .map_err(|error| error.to_string())?;
        Ok(Signed {
            stored: Stored::Oauth {
                access_token,
                refresh_token,
                expires_at,
                place: account_id.to_string(),
                redirect_uri: redirect_uri.to_owned(),
            },
            account_id: me.id.to_string(),
            account_name: me.name,
            site: account["name"].as_str().unwrap_or_default().to_owned(),
        })
    }

    /// Exchanges a Jira `code`, and finds the site and account it signed in as.
    fn jira_sign_in(&self, code: &str, redirect_uri: &str) -> Result<Signed, String> {
        let (client_id, client_secret) = self.app(Tracker::Jira).map_err(|e| e.message)?;
        let body = json!({
            "grant_type": "authorization_code",
            "client_id": client_id.expose(),
            "client_secret": client_secret.expose(),
            "code": code,
            "redirect_uri": redirect_uri,
        });
        let tokens = self
            .post(
                &format!("{}/oauth/token", self.endpoints.atlassian_auth),
                Some(&body),
            )
            .map_err(|(_, why)| why)?;
        let (access_token, refresh_token, expires_at) = token_fields(&tokens)?;
        let resources = self.get_json(
            &format!(
                "{}/oauth/token/accessible-resources",
                self.endpoints.atlassian_api
            ),
            &access_token,
        )?;
        let site = resources
            .as_array()
            .and_then(|sites| sites.first())
            .ok_or("this login may not reach any Jira site")?;
        let cloud_id = site["id"]
            .as_str()
            .ok_or("Atlassian answered a site without an id")?
            .to_owned();
        let site_name = site["url"].as_str().map_or_else(
            || site["name"].as_str().unwrap_or_default().to_owned(),
            host_of,
        );
        let token = SecretValue::new(access_token.clone()).ok_or("Jira's token is empty")?;
        let me = jira::Jira::at(
            &self.endpoints.atlassian_api,
            jira::Auth::OAuth {
                cloud_id: cloud_id.clone(),
                token,
            },
        )
        .myself()
        .map_err(|error| error.to_string())?;
        Ok(Signed {
            stored: Stored::Oauth {
                access_token,
                refresh_token,
                expires_at,
                place: cloud_id,
                redirect_uri: redirect_uri.to_owned(),
            },
            account_id: me.account_id,
            account_name: me.display_name,
            site: site_name,
        })
    }

    /// New tokens for `stored`'s refresh token. A tracker's refusal is
    /// [`Error::NeedsConnecting`].
    fn refresh(&self, tracker: Tracker, stored: Stored) -> Result<Stored, Error> {
        let Stored::Oauth {
            refresh_token,
            place,
            redirect_uri,
            ..
        } = stored
        else {
            return Ok(stored);
        };
        let Some(refresh_token) = refresh_token else {
            return Err(Error::NeedsConnecting(
                "the access expired and there is no refresh token".into(),
            ));
        };
        let (client_id, client_secret) = self
            .app(tracker)
            .map_err(|error| Error::NeedsConnecting(error.message))?;
        let answer = match tracker {
            Tracker::Basecamp => self.post(
                &with_query(
                    &format!("{}/authorization/token", self.endpoints.launchpad),
                    &[
                        ("type", "refresh"),
                        ("refresh_token", &refresh_token),
                        ("client_id", client_id.expose()),
                        ("client_secret", client_secret.expose()),
                        ("redirect_uri", &redirect_uri),
                    ],
                ),
                None,
            ),
            Tracker::Jira => self.post(
                &format!("{}/oauth/token", self.endpoints.atlassian_auth),
                Some(&json!({
                    "grant_type": "refresh_token",
                    "client_id": client_id.expose(),
                    "client_secret": client_secret.expose(),
                    "refresh_token": refresh_token,
                })),
            ),
        };
        let tokens = answer.map_err(|(refused, why)| {
            if refused {
                Error::NeedsConnecting(why)
            } else {
                Error::Unavailable(format!("cannot refresh {}'s access: {why}", name(tracker)))
            }
        })?;
        let (access_token, new_refresh, expires_at) =
            token_fields(&tokens).map_err(Error::Unavailable)?;
        Ok(Stored::Oauth {
            access_token,
            // Basecamp keeps the refresh token; Atlassian answers a new one each time.
            refresh_token: new_refresh.or(Some(refresh_token)),
            expires_at,
            place,
            redirect_uri,
        })
    }

    /// Connects Jira's project connection with the API token in the hub secret `secret`,
    /// once Jira accepts it. The token moves into the hub's own secret, out of every set a
    /// host could be granted.
    fn connect_api_token(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
        site: &str,
        email: &str,
        secret: &SecretRef,
    ) -> Result<(), ErrorInfo> {
        if tracker != Tracker::Jira || scope != ConnectionScope::Project {
            return Err(error(
                ErrorCode::BadRequest,
                "an API token connects only Jira's project connection".into(),
            ));
        }
        let site_url = if site.contains("://") {
            site.trim_end_matches('/').to_owned()
        } else {
            format!("https://{}", site.trim_end_matches('/'))
        };
        if email.trim().is_empty() || url::Url::parse(&site_url).is_err() {
            return Err(error(
                ErrorCode::BadRequest,
                "an API token needs the Jira site, such as example.atlassian.net, and the \
                 account's email"
                    .into(),
            ));
        }
        let set = match &secret.set {
            Some(set) => set.clone(),
            None => {
                let sets: Vec<String> = self
                    .with_store(|store| store.secrets())
                    .map_err(internal)?
                    .into_iter()
                    .filter(|info| info.name == secret.name)
                    .map(|info| info.set)
                    .collect();
                match sets.as_slice() {
                    [set] => set.clone(),
                    [] => return Err(no_secret(secret)),
                    _ => {
                        return Err(error(
                            ErrorCode::BadRequest,
                            format!(
                                "more than one secret set has {secret}; name it as set/{}",
                                secret.name
                            ),
                        ));
                    }
                }
            }
        };
        let token = self
            .open(&set, &secret.name)
            .map_err(internal)?
            .ok_or_else(|| no_secret(secret))?;
        let me = jira::Jira::new(jira::Auth::ApiToken {
            site: site_url.clone(),
            email: email.to_owned(),
            token: token.clone(),
        })
        .myself()
        .map_err(|why| {
            error(
                ErrorCode::BadRequest,
                format!("Jira did not accept the API token: {why}"),
            )
        })?;
        let tokens = tokens_name(tracker, scope, person);
        self.keep(
            tracker,
            scope,
            person,
            ConnectionMethod::ApiToken,
            Signed {
                stored: Stored::ApiToken {
                    site: site_url.clone(),
                    email: email.to_owned(),
                    token: token.expose().to_owned(),
                },
                account_id: me.account_id,
                account_name: me.display_name,
                site: host_of(&site_url),
            },
        )?;
        if (set.as_str(), secret.name.as_str()) != (SECRET_SET, tokens.as_str()) {
            self.with_store(|store| store.delete_secret(&set, &secret.name))
                .map_err(internal)?;
        }
        Ok(())
    }

    /// Keeps `signed`'s tokens and records it as `tracker`'s connection `scope` of `person`.
    fn keep(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
        method: ConnectionMethod,
        signed: Signed,
    ) -> Result<(), ErrorInfo> {
        let _refreshing = self
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let secret = SecretRef {
            set: Some(SECRET_SET.into()),
            name: tokens_name(tracker, scope, person),
        };
        // A project connection replaced by another owner's leaves that owner's tokens behind.
        let replaced = self
            .with_store(|store| store.tracker_link(tracker, scope, person))
            .map_err(internal)?
            .filter(|old| old.secret != secret);
        self.write_stored(&secret, tracker, &signed.stored)
            .map_err(internal)?;
        let link = TrackerLink {
            tracker,
            scope,
            person_id: person.clone(),
            method,
            secret,
            account_id: signed.account_id,
            account_name: signed.account_name,
            site: signed.site,
            connected_at: Timestamp::now(),
            error: None,
        };
        self.with_store(|store| {
            store.put_tracker_link(&link)?;
            if let Some(old) = &replaced {
                delete_secret(store, &old.secret)?;
            }
            Ok(())
        })
        .map_err(internal)?;
        info!(
            tracker = tracker.as_str(),
            scope = ?scope,
            "tracker connected"
        );
        Ok(())
    }

    /// Forgets `tracker`'s connection `scope` of `person`, and deletes its tokens.
    fn disconnect(
        &self,
        tracker: Tracker,
        scope: ConnectionScope,
        person: &PersonId,
    ) -> Result<(), ErrorInfo> {
        let _refreshing = self
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.with_store(|store| {
            if let Some(link) = store.delete_tracker_link(tracker, scope, person)? {
                delete_secret(store, &link.secret)?;
                info!(tracker = tracker.as_str(), scope = ?scope, "tracker disconnected");
            }
            Ok(())
        })
        .map_err(internal)
    }

    /// Marks `link`'s connection as needing connecting again, for `why`.
    fn mark(&self, link: &TrackerLink, why: &str) {
        warn!(
            tracker = link.tracker.as_str(),
            "tracker connection broke: {why}"
        );
        let marked = self.with_store(|store| {
            // Not if it was disconnected or connected anew meanwhile.
            match store.tracker_link(link.tracker, link.scope, &link.person_id)? {
                Some(now) if now.connected_at == link.connected_at => {
                    store.put_tracker_link(&TrackerLink {
                        error: Some(why.to_owned()),
                        ..now
                    })
                }
                _ => Ok(()),
            }
        });
        if let Err(err) = marked {
            warn!("cannot mark a tracker connection's error: {err}");
        }
    }

    /// The client id and secret of the owner's OAuth app for `tracker`.
    fn app(&self, tracker: Tracker) -> Result<(SecretValue, SecretValue), ErrorInfo> {
        let id = self
            .open(SECRET_SET, &client_id_name(tracker))
            .map_err(internal)?;
        let secret = self
            .open(SECRET_SET, &client_secret_name(tracker))
            .map_err(internal)?;
        match (id, secret) {
            (Some(id), Some(secret)) => Ok((id, secret)),
            _ => Err(error(
                ErrorCode::Unsupported,
                format!(
                    "this hub has no {} OAuth app: its owner registers one with the hub's \
                     public address and {CALLBACK_PATH} as its callback, and puts its client \
                     id and secret in the `{SECRET_SET}` secret set as {} and {}",
                    name(tracker),
                    client_id_name(tracker),
                    client_secret_name(tracker)
                ),
            )),
        }
    }

    fn read_stored(&self, secret: &SecretRef) -> Result<Option<Stored>, String> {
        let set = secret.set.as_deref().unwrap_or(SECRET_SET);
        let Some(value) = self.open(set, &secret.name)? else {
            return Ok(None);
        };
        serde_json::from_str(value.expose())
            .map(Some)
            .map_err(|_| format!("the hub cannot read the tokens in {secret}"))
    }

    fn write_stored(
        &self,
        secret: &SecretRef,
        tracker: Tracker,
        stored: &Stored,
    ) -> Result<(), String> {
        let key = self.key()?;
        let set = secret.set.clone().unwrap_or_else(|| SECRET_SET.into());
        let json = serde_json::to_string(stored).map_err(|err| err.to_string())?;
        let value = SecretValue::new(json).ok_or("the tokens are too large to keep")?;
        let sealed = key
            .seal(&set, &secret.name, &value)
            .map_err(|err| err.to_string())?;
        let description = format!("herder's {} connection; kept by the hub", name(tracker));
        let name = secret.name.clone();
        self.with_store(move |store| {
            let now = Timestamp::now();
            store.create_secret_set(&set, now)?;
            store.put_secret(&set, &name, &description, &sealed, now)?;
            Ok(())
        })
    }

    fn open(&self, set: &str, name: &str) -> Result<Option<SecretValue>, String> {
        let key = self.key()?;
        let (owned_set, owned_name) = (set.to_owned(), name.to_owned());
        let Some(sealed) =
            self.with_store(move |store| store.sealed_secret(&owned_set, &owned_name))?
        else {
            return Ok(None);
        };
        key.open(set, name, &sealed).map(Some).ok_or_else(|| {
            format!("the hub cannot decrypt {set}/{name}: it was stored under another secrets key")
        })
    }

    fn key(&self) -> Result<&SecretsKey, String> {
        self.key.as_deref().ok_or_else(|| {
            format!(
                "this hub has no secrets key, so it keeps no tracker connection; set {} \
                 (see deploy/README.md)",
                crate::hub::SECRETS_KEY_ENV
            )
        })
    }

    fn with_store<T>(
        &self,
        call: impl FnOnce(&mut HubStore) -> crate::hub::StoreResult<T>,
    ) -> Result<T, String> {
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        call(&mut store).map_err(|err| format!("the hub database failed: {err}"))
    }

    fn random_state(&self) -> Result<String, ErrorInfo> {
        let mut bytes = [0u8; 32];
        self.random.fill(&mut bytes).map_err(|_| {
            error(
                ErrorCode::Internal,
                "the system random number generator failed".into(),
            )
        })?;
        Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Posts to a sign-in service: `body` as JSON, or nothing, the parameters being in the
    /// url. Its JSON answer, or whether the service refused (a 4xx) and why.
    fn post(&self, url: &str, body: Option<&Value>) -> Result<Value, (bool, String)> {
        let request = self.agent.post(url).header("Accept", "application/json");
        let response = match body {
            Some(body) => request
                .header("Content-Type", "application/json")
                .send(body.to_string().as_bytes()),
            None => request.send_empty(),
        };
        answer(response)
    }

    fn get_json(&self, url: &str, token: &str) -> Result<Value, String> {
        let response = self
            .agent
            .get(url)
            .header("Authorization", &format!("Bearer {token}"))
            .header("Accept", "application/json")
            .call();
        answer(response).map_err(|(_, why)| why)
    }
}

/// A sign-in service's answer: its JSON, or whether it refused (a 4xx) and why. The error
/// carries the service's own words, never a token.
fn answer(
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Value, (bool, String)> {
    let mut response = response.map_err(|err| (false, format!("cannot reach it: {err}")))?;
    let status = response.status().as_u16();
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_ANSWER_BYTES)
        .read_to_string(&mut text)
        .map_err(|err| (false, format!("cannot read its answer: {err}")))?;
    let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        return Ok(json);
    }
    let why = ["error_description", "error", "message"]
        .iter()
        .find_map(|key| json[key].as_str())
        .map_or_else(|| format!("it answered {status}"), str::to_owned);
    Err(((400..500).contains(&status), why))
}

/// The access token, refresh token and expiry of a token answer.
fn token_fields(tokens: &Value) -> Result<(String, Option<String>, u64), String> {
    let access = tokens["access_token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or("the sign-in service answered no access token")?;
    let expires_in = tokens["expires_in"].as_u64().unwrap_or(3600);
    Ok((
        access.to_owned(),
        tokens["refresh_token"].as_str().map(str::to_owned),
        unix_now() + expires_in,
    ))
}

fn credential_of(tracker: Tracker, stored: Stored) -> Result<Credential, Error> {
    let unreadable = || {
        Error::NeedsConnecting(format!(
            "the hub cannot read its {} tokens; connect it again",
            name(tracker)
        ))
    };
    match (tracker, stored) {
        (
            Tracker::Basecamp,
            Stored::Oauth {
                access_token,
                place,
                ..
            },
        ) => Ok(Credential::Basecamp {
            account: place.parse().map_err(|_| unreadable())?,
            token: SecretValue::new(access_token).ok_or_else(unreadable)?,
        }),
        (
            Tracker::Jira,
            Stored::Oauth {
                access_token,
                place,
                ..
            },
        ) => Ok(Credential::Jira(jira::Auth::OAuth {
            cloud_id: place,
            token: SecretValue::new(access_token).ok_or_else(unreadable)?,
        })),
        (Tracker::Jira, Stored::ApiToken { site, email, token }) => {
            Ok(Credential::Jira(jira::Auth::ApiToken {
                site,
                email,
                token: SecretValue::new(token).ok_or_else(unreadable)?,
            }))
        }
        (Tracker::Basecamp, Stored::ApiToken { .. }) => Err(unreadable()),
    }
}

fn delete_secret(store: &mut HubStore, secret: &SecretRef) -> crate::hub::StoreResult<()> {
    store.delete_secret(secret.set.as_deref().unwrap_or(SECRET_SET), &secret.name)?;
    Ok(())
}

fn connection(link: TrackerLink) -> TrackerConnection {
    TrackerConnection {
        method: link.method,
        account_name: link.account_name,
        site: link.site,
        connected_by: link.person_id,
        connected_at: link.connected_at,
        error: link.error,
    }
}

fn with_query(base: &str, pairs: &[(&str, &str)]) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    format!("{base}?{query}")
}

/// The host of `url`, such as `example.atlassian.net`; `url` itself when it has none.
fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_owned();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_else(|| url.to_owned())
}

/// The tracker's name, for people.
pub fn name(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::Basecamp => "Basecamp",
        Tracker::Jira => "Jira",
    }
}

fn connection_name(tracker: Tracker, scope: ConnectionScope) -> String {
    match scope {
        ConnectionScope::Project => format!("{}'s project connection", name(tracker)),
        ConnectionScope::Yours => format!("your {} connection", name(tracker)),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn no_secret(secret: &SecretRef) -> ErrorInfo {
    error(
        ErrorCode::NotFound,
        format!("the hub holds no secret {secret}; put the API token on the hub first"),
    )
}

fn internal(message: String) -> ErrorInfo {
    error(ErrorCode::Internal, message)
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}

#[cfg(test)]
mod tests;
