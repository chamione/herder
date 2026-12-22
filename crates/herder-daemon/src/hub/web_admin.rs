//! Web artifacts as the hub's owners administer them (`get_web_artifacts` and the commands
//! after it): the settings in effect, applied while the hub runs, checks of HTTPS and
//! storage, and the artifacts it publishes.
//!
//! The settings are the body of a `[hub.web]` table, read by [`config::read_hub_web`]
//! wherever they come from. When the config file has the table, deployment config manages
//! them and owners only see and check them. Otherwise owners set them, and they are kept in
//! `<data_dir>/web.toml`, replaced atomically: a change the hub cannot write changes nothing.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use herder_protocol::{
    ArtifactId, ErrorCode, ErrorInfo, PublishedArtifact, WebArtifactSettings, WebArtifacts,
    WebArtifactsCheck, WebArtifactsProbe,
};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use object_store::{ObjectStore, ObjectStoreExt, path::Path as ObjectPath};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ulid::Ulid;

use super::artifact_storage;
use super::artifacts::Artifacts;
use super::chat::Chat;
use super::edits::Edits;
use super::sign_in::SignIn;
use super::store::HubStore;
use super::web::{self, WebState};
use crate::auth::Auth;
use crate::auth::browser::BrowserLogins;
use crate::config::{self, ArtifactStorage, Config, HubWebConfig};

/// How long each check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// What browser sign-in and the artifact chat on the web hostname need of the hub.
pub(crate) struct Browsers {
    pub(crate) logins: Arc<BrowserLogins>,
    pub(crate) auth: Arc<Auth>,
    pub(crate) store: Arc<Mutex<HubStore>>,
}

/// The hub's web artifacts.
pub(crate) struct WebAdmin {
    root: PathBuf,
    /// `<data_dir>/web.toml`.
    path: PathBuf,
    /// Whether the config file's `[hub.web]` table manages the settings.
    deployment: bool,
    state: Arc<WebState>,
    browsers: Browsers,
    /// TLS for HTTPS checks: the web's CAs, as a browser checks them.
    tls: Arc<rustls::ClientConfig>,
    /// The settings in effect, for `get_web_artifacts` while a change or check runs.
    settings: Mutex<WebArtifactSettings>,
    /// What runs for them; locked across a change or check, so they run one at a time.
    running: tokio::sync::Mutex<Running>,
    shutdown: CancellationToken,
}

/// The listener and retention task that run for the settings in effect.
#[derive(Default)]
struct Running {
    /// The address the listener was configured with, and what stops it.
    listener: Option<(SocketAddr, CancellationToken)>,
    /// Stops the task that expires versions.
    retention: Option<CancellationToken>,
}

/// What a change opened before it is kept: dropped, it leaves the hub as it was.
struct Prepared {
    artifacts: Option<Arc<Artifacts>>,
    sign_in: Option<Arc<SignIn>>,
    /// The edit requests, opened the first time publishing is on.
    edits: Option<Arc<Edits>>,
    /// A listener bound for a new address; `None` keeps the one running.
    listener: Option<TcpListener>,
}

impl WebAdmin {
    /// Starts what the settings in effect ask for: the config file's `[hub.web]` table, or
    /// else what owners kept under `root`. Fails, as a broken `[hub.web]` table does, when a
    /// listener or storage cannot be opened.
    pub(crate) async fn start(
        config: &Config,
        root: &Path,
        state: Arc<WebState>,
        browsers: Browsers,
        shutdown: CancellationToken,
    ) -> Result<Arc<Self>> {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let provider = crate::ring_provider();
        let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self::start_with(config, root, state, browsers, Arc::new(tls), shutdown).await
    }

    /// [`Self::start`], checking HTTPS with `tls`.
    async fn start_with(
        config: &Config,
        root: &Path,
        state: Arc<WebState>,
        browsers: Browsers,
        tls: Arc<rustls::ClientConfig>,
        shutdown: CancellationToken,
    ) -> Result<Arc<Self>> {
        let path = root.join("web.toml");
        let (settings, web, deployment) = match &config.hub_web_settings {
            Some(settings) => (settings.clone(), config.hub_web.clone(), true),
            None => match std::fs::read_to_string(&path) {
                Ok(text) => {
                    let (settings, web) = config::read_hub_web(&text)
                        .with_context(|| format!("reading {}", path.display()))?;
                    (settings, web, false)
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    (WebArtifactSettings::default(), None, false)
                }
                Err(err) => {
                    return Err(err).with_context(|| format!("reading {}", path.display()));
                }
            },
        };
        let admin = Arc::new(Self {
            root: root.to_owned(),
            path,
            deployment,
            state,
            browsers,
            tls,
            settings: Mutex::new(settings.clone()),
            running: tokio::sync::Mutex::new(Running::default()),
            shutdown,
        });
        {
            let mut running = admin.running.lock().await;
            let prepared = admin.prepare(&running, web.as_ref()).await?;
            admin.switch(&mut running, settings, web.as_ref(), prepared);
        }
        Ok(admin)
    }

    /// Answers `get_web_artifacts`.
    pub(crate) fn get(&self) -> WebArtifacts {
        WebArtifacts {
            settings: self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            deployment: self.deployment,
            storage_keys: artifact_storage::keys_in_env(),
        }
    }

    /// Answers `set_web_artifacts`: checks `settings` as the config file's table would be,
    /// opens what they need, keeps them, and only then switches to them.
    pub(crate) async fn set(
        &self,
        settings: WebArtifactSettings,
    ) -> Result<WebArtifacts, ErrorInfo> {
        if self.deployment {
            return Err(error(
                ErrorCode::Conflict,
                "deployment config manages this hub's web artifacts: change the [hub.web] \
                 table of its config file instead"
                    .into(),
            ));
        }
        let text = config::hub_web_toml(&settings);
        let (settings, web) = config::read_hub_web(&text).map_err(bad_request)?;
        let mut running = self.running.lock().await;
        let prepared = self
            .prepare(&running, web.as_ref())
            .await
            .map_err(bad_request)?;
        config::write_atomically(&self.path, text.as_bytes()).map_err(|err| {
            error(
                ErrorCode::Internal,
                format!(
                    "cannot keep the settings in {}, so nothing changed: {err}",
                    self.path.display()
                ),
            )
        })?;
        self.switch(&mut running, settings, web.as_ref(), prepared);
        Ok(self.get())
    }

    /// Answers `check_web_artifacts`: checks `settings` as if enabled, keeping nothing.
    pub(crate) async fn check(
        &self,
        settings: WebArtifactSettings,
    ) -> Result<WebArtifactsCheck, ErrorInfo> {
        let settings = WebArtifactSettings {
            enabled: true,
            ..settings
        };
        let (_, web) =
            config::read_hub_web(&config::hub_web_toml(&settings)).map_err(bad_request)?;
        let web = web.ok_or_else(|| {
            error(
                ErrorCode::Internal,
                "enabled settings resolved to none".into(),
            )
        })?;
        let running = self.running.lock().await;
        let serving = running.listener.as_ref().map(|(listen, _)| *listen);
        let (https, storage) = tokio::join!(
            self.check_https(&web, serving),
            self.check_storage(&web.storage)
        );
        drop(running);
        Ok(WebArtifactsCheck { https, storage })
    }

    /// Answers `list_published_artifacts`.
    pub(crate) async fn list(&self) -> Result<Vec<PublishedArtifact>, ErrorInfo> {
        self.published()?.list().await.map_err(internal)
    }

    /// Answers `unpublish_artifact`.
    pub(crate) async fn unpublish(&self, artifact: ArtifactId) -> Result<(), ErrorInfo> {
        let removed = self
            .published()?
            .unpublish(artifact.clone())
            .await
            .map_err(internal)?;
        if !removed {
            return Err(error(
                ErrorCode::NotFound,
                format!("this hub publishes no artifact {artifact}"),
            ));
        }
        info!(%artifact, "artifact unpublished by an owner");
        Ok(())
    }

    /// The hub's public address, while web artifacts are on.
    pub(crate) fn public_url(&self) -> Option<url::Url> {
        self.state
            .artifacts()
            .map(|artifacts| artifacts.origin().clone())
    }

    fn published(&self) -> Result<Arc<Artifacts>, ErrorInfo> {
        self.state.artifacts().ok_or_else(|| {
            error(
                ErrorCode::Unsupported,
                "web artifacts are off on this hub".into(),
            )
        })
    }

    /// Opens the storage and binds the listener `web` needs, leaving what runs untouched.
    async fn prepare(&self, running: &Running, web: Option<&HubWebConfig>) -> Result<Prepared> {
        let Some(web) = web else {
            return Ok(Prepared {
                artifacts: None,
                sign_in: None,
                edits: None,
                listener: None,
            });
        };
        let objects = artifact_storage::open(&web.storage, &self.root)?;
        let artifacts = Artifacts::open(
            &self.root,
            objects,
            web.public_url.clone(),
            web.retention_days,
        )?;
        let edits = match self.state.edits.get() {
            Some(_) => None,
            None => Some(Arc::new(Edits::open(
                &self.root,
                self.state.artifacts.subscribe(),
            )?)),
        };
        let sign_in = SignIn::new(
            Arc::clone(&self.browsers.logins),
            Arc::clone(&self.browsers.auth),
            &web.public_url,
        );
        let listener = match &running.listener {
            Some((listen, _)) if *listen == web.listen => None,
            _ => web::bind(Some(web)).await?,
        };
        Ok(Prepared {
            artifacts: Some(Arc::new(artifacts)),
            sign_in: Some(Arc::new(sign_in)),
            edits,
            listener,
        })
    }

    /// Switches to `settings`, which resolved to `web`, with what [`Self::prepare`] opened.
    fn switch(
        &self,
        running: &mut Running,
        settings: WebArtifactSettings,
        web: Option<&HubWebConfig>,
        prepared: Prepared,
    ) {
        if let Some(retention) = running.retention.take() {
            retention.cancel();
        }
        match (web, prepared.listener) {
            (None, _) => {
                if let Some((_, listener)) = running.listener.take() {
                    listener.cancel();
                }
            }
            (Some(web), Some(listener)) => {
                if let Some((_, old)) = running.listener.take() {
                    old.cancel();
                }
                let stop = self.shutdown.child_token();
                tokio::spawn(web::serve(listener, Arc::clone(&self.state), stop.clone()));
                running.listener = Some((web.listen, stop));
            }
            (Some(_), None) => {}
        }
        if let Some(artifacts) = &prepared.artifacts {
            let stop = self.shutdown.child_token();
            tokio::spawn(Arc::clone(artifacts).retain(stop.clone()));
            running.retention = Some(stop);
        }
        if let Some(edits) = prepared.edits {
            // Opened only while none was set, under the lock every change takes.
            let _ = self.state.edits.set(edits);
        }
        let chat = match (
            &prepared.artifacts,
            prepared.sign_in,
            self.state.edits.get(),
        ) {
            (Some(artifacts), Some(sign_in), Some(edits)) => Some(Arc::new(Chat {
                edits: Arc::clone(edits),
                artifacts: Arc::clone(artifacts),
                sign_in,
                store: Arc::clone(&self.browsers.store),
            })),
            _ => None,
        };
        self.state.set_pages(chat);
        self.state.artifacts.send_replace(prepared.artifacts);
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = settings;
    }

    /// Requests `/healthz` at the public URL over HTTPS, and expects this hub's listener to
    /// answer: the one `serving` on `web.listen`, or one bound there for the check.
    async fn check_https(
        &self,
        web: &HubWebConfig,
        serving: Option<SocketAddr>,
    ) -> WebArtifactsProbe {
        let origin = web.public_url.as_str().trim_end_matches('/').to_owned();
        let token = Ulid::generate().to_string();
        let _check = self.state.expect_check(token.clone());
        let _listener = if serving == Some(web.listen) {
            None
        } else {
            match TcpListener::bind(web.listen).await {
                Ok(listener) => {
                    let stop = self.shutdown.child_token();
                    tokio::spawn(web::serve(listener, Arc::clone(&self.state), stop.clone()));
                    Some(stop.drop_guard())
                }
                Err(err) => {
                    return failed(format!("the hub cannot listen on {}: {err}", web.listen));
                }
            }
        };
        let url = format!("{origin}/healthz?check={token}");
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config((*self.tls).clone())
            .https_only()
            .enable_http1()
            .build();
        let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(https);
        let answer = async {
            let uri: hyper::Uri = url.parse()?;
            let response = client.get(uri).await?;
            let status = response.status();
            let body = response.into_body().collect().await?.to_bytes();
            anyhow::Ok((status, body))
        };
        match tokio::time::timeout(CHECK_TIMEOUT, answer).await {
            Err(_) => failed(format!("{origin} did not answer in {CHECK_TIMEOUT:?}")),
            Ok(Err(err)) => failed(format!("cannot reach {origin}: {}", chain(&err))),
            Ok(Ok((status, _))) if status != hyper::StatusCode::OK => failed(format!(
                "{origin} answered {status}: point its HTTPS proxy, tunnel or ingress at {}",
                web.listen
            )),
            Ok(Ok((_, body))) if body != token.as_bytes() => failed(format!(
                "{origin} answered, but not from this hub's web listener: point its HTTPS \
                 proxy, tunnel or ingress at {}",
                web.listen
            )),
            Ok(Ok(_)) => passed(format!("{origin} reaches this hub over HTTPS")),
        }
    }

    /// Writes, reads back and deletes a disposable object in `storage`.
    async fn check_storage(&self, storage: &ArtifactStorage) -> WebArtifactsProbe {
        match artifact_storage::open(storage, &self.root) {
            Ok(objects) => check_objects(objects.as_ref(), storage).await,
            // Opening reads nothing remote: what fails is the environment or the folder.
            Err(err) => failed(chain(&err)),
        }
    }
}

/// Writes, reads back and deletes a disposable object in `objects`, which `storage` opened.
async fn check_objects(objects: &dyn ObjectStore, storage: &ArtifactStorage) -> WebArtifactsProbe {
    let location = ObjectPath::from(format!("checks/{}", Ulid::generate()));
    let written = Bytes::from(Ulid::generate().to_string());
    let check = async {
        objects.put(&location, written.clone().into()).await?;
        let read = objects.get(&location).await?.bytes().await;
        let deleted = objects.delete(&location).await;
        let read = read?;
        deleted?;
        Ok::<_, object_store::Error>(read)
    };
    match tokio::time::timeout(CHECK_TIMEOUT, check).await {
        Err(_) => failed(format!("storage did not answer in {CHECK_TIMEOUT:?}")),
        Ok(Err(err)) => {
            warn!("checking artifact storage failed: {err}");
            failed(storage_failure(&err).to_owned())
        }
        Ok(Ok(read)) if read != written => {
            failed("storage answered with other bytes than the hub wrote".to_owned())
        }
        Ok(Ok(_)) => passed(match storage {
            ArtifactStorage::Disk => "the hub wrote, read and deleted a file in its data \
                                      directory"
                .to_owned(),
            ArtifactStorage::S3(bucket) => format!(
                "the hub wrote, read and deleted an object in the bucket {}",
                bucket.bucket
            ),
        }),
    }
}

/// What went wrong with storage, in words that hold nothing the service sent: its errors
/// can quote requests and answers, which the hub's log keeps.
fn storage_failure(err: &object_store::Error) -> &'static str {
    match err {
        object_store::Error::NotFound { .. } => {
            "storage has no such bucket, or lost the object the hub wrote; see the hub's log"
        }
        object_store::Error::PermissionDenied { .. }
        | object_store::Error::Unauthenticated { .. } => {
            "storage refused the hub's keys: they need to read, write and delete objects in \
             the bucket"
        }
        _ => "storage did not take the request; see the hub's log for the details",
    }
}

/// `err` with its causes, one line.
fn chain(err: &dyn std::fmt::Display) -> String {
    let text = format!("{err:#}");
    text.lines().collect::<Vec<_>>().join(" ")
}

fn passed(message: String) -> WebArtifactsProbe {
    WebArtifactsProbe { ok: true, message }
}

fn failed(message: String) -> WebArtifactsProbe {
    WebArtifactsProbe { ok: false, message }
}

fn error(code: ErrorCode, message: String) -> ErrorInfo {
    ErrorInfo { code, message }
}

fn bad_request(err: anyhow::Error) -> ErrorInfo {
    error(ErrorCode::BadRequest, format!("{err:#}"))
}

fn internal(err: anyhow::Error) -> ErrorInfo {
    error(ErrorCode::Internal, format!("{err:#}"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use herder_protocol::{
        ArtifactVersion, ArtifactVersionId, Attachment, AttachmentData, AttachmentId,
        Bytes as FileBytes, FILE_MEDIA_TYPE, HostId, SessionId, WebArtifactStorage,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;
    use crate::config::S3Storage;

    /// A hub's data directory and its config file, holding `web` as its `[hub.web]` table.
    struct Hub {
        dir: tempfile::TempDir,
        config: Config,
    }

    impl Hub {
        fn new(web: Option<&str>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("db")).unwrap();
            let path = dir.path().join("daemon.toml");
            let table = web
                .map(|web| format!("[hub.web]\n{web}"))
                .unwrap_or_default();
            std::fs::write(&path, format!("mode = 'hub'\n{table}")).unwrap();
            let config = Config::load_file(&path).unwrap();
            Self { dir, config }
        }

        async fn start(&self, tls: rustls::ClientConfig) -> (Arc<WebAdmin>, Arc<WebState>) {
            let state = Arc::new(WebState::default());
            let browsers = Browsers {
                logins: Arc::new(BrowserLogins::open(self.dir.path()).unwrap()),
                auth: Arc::new(Auth::open(self.dir.path()).unwrap()),
                store: Arc::new(Mutex::new(
                    HubStore::open(self.dir.path().join("hub.db")).unwrap(),
                )),
            };
            let admin = WebAdmin::start_with(
                &self.config,
                self.dir.path(),
                Arc::clone(&state),
                browsers,
                Arc::new(tls),
                CancellationToken::new(),
            )
            .await
            .unwrap();
            (admin, state)
        }
    }

    /// A port nothing listens on now.
    async fn free_port() -> SocketAddr {
        TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
    }

    fn settings(listen: SocketAddr, public_url: &str) -> WebArtifactSettings {
        WebArtifactSettings {
            enabled: true,
            listen: Some(listen.to_string()),
            public_url: Some(public_url.to_owned()),
            retention_days: Some(30),
            storage: WebArtifactStorage::Disk,
        }
    }

    async fn healthz(addr: SocketAddr) -> Option<String> {
        let mut socket = TcpStream::connect(addr).await.ok()?;
        socket
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: web\r\n\r\n")
            .await
            .ok()?;
        let mut response = String::new();
        socket.read_to_string(&mut response).await.ok()?;
        Some(response)
    }

    /// A certificate for `localhost`, and a client config that trusts it.
    fn localhost() -> (rcgen::CertifiedKey<rcgen::KeyPair>, rustls::ClientConfig) {
        let key = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(key.cert.der().clone()).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(Arc::new(crate::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        (key, client)
    }

    /// Terminates TLS with `key` on a port of its own and forwards each connection to
    /// `upstream`, as an operator's ingress does.
    async fn ingress(
        upstream: SocketAddr,
        key: &rcgen::CertifiedKey<rcgen::KeyPair>,
    ) -> SocketAddr {
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(crate::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![key.cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    if let Ok(mut plain) = TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut tls, &mut plain).await;
                    }
                });
            }
        });
        addr
    }

    fn web_pki() -> rustls::ClientConfig {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        rustls::ClientConfig::builder_with_provider(Arc::new(crate::ring_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth()
    }

    #[tokio::test]
    async fn owners_settings_apply_at_once_and_read_as_deployment_config_does() {
        let hub = Hub::new(None);
        let (admin, state) = hub.start(web_pki()).await;
        let got = admin.get();
        assert_eq!(got.settings, WebArtifactSettings::default());
        assert!(!got.deployment);
        assert!(state.artifacts().is_none());

        let listen = free_port().await;
        let mut wanted = settings(listen, "https://web.example.com");
        let set = admin.set(wanted.clone()).await.unwrap();
        assert_eq!(set.settings, wanted);
        assert!(state.artifacts().is_some());
        // Browsers sign in, and artifacts are edited and chatted about, from then on.
        assert!(state.sign_in().is_some());
        assert!(state.chat().is_some());
        assert!(state.edits.get().is_some());
        assert!(healthz(listen).await.unwrap().starts_with("HTTP/1.1 200"));

        // What owners keep is the body of a [hub.web] table, and the hub reads it as one.
        let kept = std::fs::read_to_string(hub.dir.path().join("web.toml")).unwrap();
        let deployed = Hub::new(Some(&kept));
        assert_eq!(deployed.config.hub_web_settings.as_ref(), Some(&wanted));
        assert_eq!(
            deployed.config.hub_web,
            config::read_hub_web(&kept).unwrap().1
        );

        // A hub started again runs what owners kept.
        let again = Hub {
            dir: tempfile::TempDir::new().unwrap(),
            config: hub.config.clone(),
        };
        std::fs::create_dir(again.dir.path().join("db")).unwrap();
        std::fs::write(again.dir.path().join("web.toml"), &kept).unwrap();
        wanted.listen = Some(free_port().await.to_string());
        std::fs::write(
            again.dir.path().join("web.toml"),
            config::hub_web_toml(&wanted),
        )
        .unwrap();
        let (restarted, restarted_state) = again.start(web_pki()).await;
        assert_eq!(restarted.get().settings, wanted);
        assert!(restarted_state.artifacts().is_some());

        // Turning it off stops the listener and publication at once; the bucket stays set.
        wanted = WebArtifactSettings {
            enabled: false,
            ..settings(listen, "https://web.example.com")
        };
        admin.set(wanted.clone()).await.unwrap();
        assert!(state.artifacts().is_none());
        assert!(state.sign_in().is_none());
        assert!(state.chat().is_none());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(healthz(listen).await.is_none());
        assert_eq!(admin.get().settings, wanted);
    }

    #[tokio::test]
    async fn deployment_config_is_shown_and_checked_but_not_changed() {
        let listen = free_port().await;
        let hub = Hub::new(Some(&format!(
            "listen = '{listen}'\npublic_url = 'https://web.example.com'\n\
             [hub.web.storage]\nkind = 's3'\nbucket = 'herder'"
        )));
        let (admin, state) = hub.start(web_pki()).await;
        let got = admin.get();
        assert!(got.deployment);
        assert!(!got.settings.enabled);
        assert_eq!(
            got.settings.storage,
            WebArtifactStorage::S3 {
                bucket: "herder".into(),
                endpoint: None,
                region: None,
                path_style: true,
            }
        );
        let refused = admin
            .set(settings(listen, "https://web.example.com"))
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        assert!(state.artifacts().is_none());
        assert!(!hub.dir.path().join("web.toml").exists());
    }

    #[tokio::test]
    async fn invalid_settings_and_a_failed_write_change_nothing() {
        let hub = Hub::new(None);
        let (admin, state) = hub.start(web_pki()).await;
        let listen = free_port().await;
        for (settings, says) in [
            (
                settings(listen, "http://web.example.com"),
                "hub.web.public_url",
            ),
            (
                settings(listen, "https://web.example.com/path"),
                "hub.web.public_url",
            ),
            (
                WebArtifactSettings {
                    listen: Some("nowhere".into()),
                    ..settings(listen, "https://web.example.com")
                },
                "socket address",
            ),
            (
                WebArtifactSettings {
                    retention_days: Some(0),
                    ..settings(listen, "https://web.example.com")
                },
                "retention_days",
            ),
            (
                WebArtifactSettings {
                    storage: WebArtifactStorage::S3 {
                        bucket: "b".into(),
                        endpoint: Some("https://key:secret@r2.example.com".into()),
                        region: None,
                        path_style: true,
                    },
                    ..settings(listen, "https://web.example.com")
                },
                "without credentials",
            ),
        ] {
            let refused = admin.set(settings.clone()).await.unwrap_err();
            assert_eq!(refused.code, ErrorCode::BadRequest, "{settings:?}");
            assert!(refused.message.contains(says), "{}", refused.message);
            assert!(!refused.message.contains("secret@"), "{}", refused.message);
            let checked = admin.check(settings).await.unwrap_err();
            assert_eq!(checked.code, ErrorCode::BadRequest);
        }

        let before = settings(listen, "https://web.example.com");
        admin.set(before.clone()).await.unwrap();
        let kept = std::fs::read(hub.dir.path().join("web.toml")).unwrap();
        // The file cannot be replaced: a directory with something in it is in its way.
        std::fs::remove_file(hub.dir.path().join("web.toml")).unwrap();
        std::fs::create_dir_all(hub.dir.path().join("web.toml/blocked")).unwrap();
        let moved = free_port().await;
        let refused = admin
            .set(settings(moved, "https://other.example.com"))
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Internal);
        assert!(refused.message.contains("nothing changed"));
        assert_eq!(admin.get().settings, before);
        assert!(state.artifacts().is_some());
        assert!(healthz(listen).await.unwrap().starts_with("HTTP/1.1 200"));
        assert!(healthz(moved).await.is_none());
        assert!(!kept.is_empty());
    }

    #[tokio::test]
    async fn https_is_checked_through_ingress_to_this_hubs_listener() {
        let hub = Hub::new(None);
        let listen = free_port().await;
        let (key, tls) = localhost();
        let port = ingress(listen, &key).await;
        let (admin, _) = hub.start(tls.clone()).await;
        let origin = format!("https://localhost:{}", port.port());

        // Before it is enabled, the check binds the listener itself, and lets it go after.
        let check = admin.check(settings(listen, &origin)).await.unwrap();
        assert!(check.https.ok, "{}", check.https.message);
        assert!(check.storage.ok, "{}", check.storage.message);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(healthz(listen).await.is_none());

        admin.set(settings(listen, &origin)).await.unwrap();
        let check = admin.check(settings(listen, &origin)).await.unwrap();
        assert!(check.https.ok, "{}", check.https.message);

        // Ingress that reaches some other server, or nothing.
        let elsewhere = free_port().await;
        let other = TcpListener::bind(elsewhere).await.unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = other.accept().await {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                    .await;
            }
        });
        let wrong = ingress(elsewhere, &key).await;
        let wrong = format!("https://localhost:{}", wrong.port());
        let check = admin.check(settings(listen, &wrong)).await.unwrap();
        assert!(!check.https.ok);
        assert!(
            check.https.message.contains("not from this hub"),
            "{}",
            check.https.message
        );
        let nothing = format!("https://localhost:{}", free_port().await.port());
        let check = admin.check(settings(listen, &nothing)).await.unwrap();
        assert!(!check.https.ok);
        assert!(check.https.message.starts_with("cannot reach"));

        // A certificate the web's CAs did not sign fails, as in a browser.
        let elsewhere = Hub::new(None);
        let (strict, _) = elsewhere.start(web_pki()).await;
        let check = strict.check(settings(free_port().await, &origin)).await;
        let check = check.unwrap();
        assert!(!check.https.ok);
        assert!(
            check.https.message.contains("certificate"),
            "{}",
            check.https.message
        );
    }

    #[tokio::test]
    async fn a_refused_bucket_is_reported_without_what_it_sent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let body = "<Error><Code>SignatureDoesNotMatch</Code>\
                            <AWSAccessKeyId>fake-access-key</AWSAccessKeyId>\
                            <StringToSign>leaked</StringToSign></Error>";
                let _ = stream
                    .write_all(
                        format!(
                            "HTTP/1.1 403 Forbidden\r\ncontent-length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        let bucket = S3Storage {
            bucket: "artifacts".into(),
            endpoint: Some(url::Url::parse(&format!("http://{addr}")).unwrap()),
            region: Some("auto".into()),
            path_style: true,
        };
        let objects = artifact_storage::s3(
            &bucket,
            artifact_storage::Credentials {
                access_key_id: "fake-access-key".into(),
                secret_access_key: "fake-secret-key".into(),
            },
        )
        .unwrap();
        let probe = check_objects(objects.as_ref(), &ArtifactStorage::S3(bucket)).await;
        assert!(!probe.ok);
        for leaked in ["fake-access-key", "fake-secret-key", "leaked", "Signature"] {
            assert!(!probe.message.contains(leaked), "{}", probe.message);
        }
        assert!(
            probe.message.contains("refused the hub's keys"),
            "{}",
            probe.message
        );
    }

    #[tokio::test]
    async fn a_bucket_without_keys_in_the_environment_names_them() {
        let hub = Hub::new(None);
        let (admin, _) = hub.start(web_pki()).await;
        let storage = ArtifactStorage::S3(S3Storage {
            bucket: "artifacts".into(),
            endpoint: None,
            region: None,
            path_style: true,
        });
        if artifact_storage::keys_in_env() {
            return;
        }
        let probe = admin.check_storage(&storage).await;
        assert!(!probe.ok);
        assert!(probe.message.contains("HERDER_ARTIFACTS_ACCESS_KEY_ID"));
    }

    #[tokio::test]
    async fn owners_list_and_unpublish_artifacts_and_neither_link_serves() {
        let hub = Hub::new(None);
        let (admin, state) = hub.start(web_pki()).await;
        assert_eq!(admin.list().await.unwrap_err().code, ErrorCode::Unsupported);
        let listen = free_port().await;
        admin
            .set(settings(listen, "https://web.example.com"))
            .await
            .unwrap();
        let artifacts = state.artifacts().unwrap();
        let artifact = herder_protocol::ArtifactId::new(Ulid::generate().to_string());
        let mut base = None;
        let mut versions = Vec::new();
        for text in ["one", "two"] {
            let version = ArtifactVersion {
                artifact_id: artifact.clone(),
                version_id: ArtifactVersionId::new(Ulid::generate().to_string()),
                base_version_id: base.clone(),
            };
            artifacts
                .publish(
                    HostId::new("host"),
                    version.clone(),
                    "Plan".into(),
                    AttachmentData {
                        session_id: SessionId::new("session"),
                        attachment: Attachment {
                            attachment_id: AttachmentId::new("attachment"),
                            media_type: FILE_MEDIA_TYPE.to_owned(),
                            size: text.len() as u64,
                            name: Some("plan.html".into()),
                        },
                        data: FileBytes(text.as_bytes().to_vec()),
                    },
                    false,
                )
                .await
                .unwrap();
            base = Some(version.version_id.clone());
            versions.push(version.version_id);
        }
        let listed = admin.list().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].artifact_id, artifact);
        assert_eq!(listed[0].title.as_deref(), Some("Plan"));
        assert_eq!(listed[0].versions, 2);
        assert_eq!(listed[0].latest_version_id, versions[1]);
        assert_eq!(
            listed[0].url,
            format!("https://web.example.com/a/{artifact}")
        );

        admin.unpublish(artifact.clone()).await.unwrap();
        assert!(admin.list().await.unwrap().is_empty());
        assert!(
            artifacts
                .get(artifact.as_str(), None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            artifacts
                .get(artifact.as_str(), Some(versions[0].as_str()))
                .await
                .unwrap()
                .is_none()
        );
        let stored = std::fs::read_dir(hub.dir.path().join("artifacts"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .count();
        assert_eq!(stored, 0, "the versions' bytes are deleted too");
        assert_eq!(
            admin.unpublish(artifact).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }
}
