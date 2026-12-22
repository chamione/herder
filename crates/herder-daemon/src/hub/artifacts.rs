//! Published artifacts: their bytes committed to storage before a public link is returned,
//! and their timeline in the hub's artifact database.
//!
//! Bytes go to storage before their version is recorded, and expired versions leave the
//! timeline before their bytes are deleted, so every version a reader finds is readable.

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use herder_protocol::{
    ArtifactEditId, ArtifactId, ArtifactPublishRefusal as Refusal, ArtifactVersion,
    ArtifactVersionId, AttachmentData, HostId, MAX_FILE_BYTES, PublishedArtifact, Timestamp,
};
use herder_store::{ArtifactPublication, Store, StoredArtifactVersion};
use object_store::{ObjectStore, ObjectStoreExt, path::Path as ObjectPath};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ulid::Ulid;

pub(crate) struct Upload {
    pub(super) version: ArtifactVersion,
    /// The edit request the publishing session runs, if any.
    pub(super) edit: Option<ArtifactEditId>,
    pub(super) title: String,
    pub(super) file: AttachmentData,
    pub(super) answer: oneshot::Sender<Result<String, Refusal>>,
}

#[derive(Default)]
pub(crate) struct HostPublications {
    connection: watch::Sender<Option<mpsc::Sender<Upload>>>,
}

impl HostPublications {
    /// Whether the hub's connection takes publications now.
    #[cfg(test)]
    pub(super) fn connected(&self) -> bool {
        self.connection
            .borrow()
            .as_ref()
            .is_some_and(|sender| !sender.is_closed())
    }

    pub(super) fn connect(&self) -> mpsc::Receiver<Upload> {
        let (sender, receiver) = mpsc::channel(4);
        self.connection.send_replace(Some(sender));
        receiver
    }

    /// Publishes `version` through the hub, for the edit request `edit` when the session runs
    /// one; `None` when the hub is not connected, which fails an edit instead.
    pub(crate) async fn publish(
        &self,
        version: ArtifactVersion,
        title: String,
        file: AttachmentData,
        edit: Option<ArtifactEditId>,
    ) -> Result<Option<String>, String> {
        let connection = self.connection.borrow().clone();
        let Some(connection) = connection.filter(|sender| !sender.is_closed()) else {
            if edit.is_some() {
                return Err("the hub is not connected; publish again in a minute".to_owned());
            }
            return Ok(None);
        };
        let (answer, response) = oneshot::channel();
        let editing = edit.is_some();
        connection
            .try_send(Upload {
                version,
                edit,
                title,
                file,
                answer,
            })
            .map_err(|_| "the hub publication connection is busy or closed".to_owned())?;
        match tokio::time::timeout(Duration::from_secs(30), response).await {
            Ok(Ok(Ok(url))) => Ok(Some(url)),
            Ok(Ok(Err(Refusal::Conflict))) if editing => Err(
                "another edit of this artifact landed first; stop here: the person who asked \
                 can retry on the latest version"
                    .to_owned(),
            ),
            Ok(Ok(Err(reason))) => Err(refused(reason).to_owned()),
            _ => Err("the hub did not acknowledge the artifact".to_owned()),
        }
    }
}

/// What an agent should do about the hub refusing its artifact.
fn refused(reason: Refusal) -> &'static str {
    match reason {
        Refusal::Disabled => "the hub no longer publishes artifacts; it stays in this thread",
        Refusal::Forbidden => {
            "the hub refused: this artifact belongs to another host or session; publish a new \
             artifact instead"
        }
        Refusal::Invalid => "the hub refused the artifact as invalid: check its title and size",
        Refusal::Conflict => {
            "the artifact changed since this session last published it; publish a new \
             artifact, or ask the user which version to build on"
        }
        Refusal::Unavailable => "the hub's artifact storage is unavailable; retry later",
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Content {
    host: HostId,
    pub(super) title: String,
    pub(super) file: AttachmentData,
}

/// An artifact's versions, newest first, each with its title.
pub(super) type History = Vec<(StoredArtifactVersion, String)>;

pub(super) struct Artifacts {
    objects: Arc<dyn ObjectStore>,
    origin: url::Url,
    /// How long after publication a version may be dropped, unless it is the head.
    retention: Option<Duration>,
    timeline: Arc<Mutex<Store>>,
}

impl Artifacts {
    /// The artifacts whose timeline is in `root`'s database and whose bytes are in `objects`.
    pub(super) fn open(
        root: &Path,
        objects: Arc<dyn ObjectStore>,
        origin: url::Url,
        retention_days: Option<u32>,
    ) -> Result<Self> {
        Ok(Self {
            objects,
            origin,
            retention: retention_days
                .map(|days| Duration::from_secs(u64::from(days) * 24 * 60 * 60)),
            timeline: Arc::new(Mutex::new(Store::open(root.join("db/artifacts.db"))?)),
        })
    }

    /// The public origin its links are on.
    pub(super) fn origin(&self) -> &url::Url {
        &self.origin
    }

    /// Commits `version` and returns its link. Only the session that published the head may
    /// follow it, unless `by_edit`: the caller authorized the version by an edit request
    /// ([`super::edits`]), and only the head check applies.
    pub(super) async fn publish(
        &self,
        host: HostId,
        version: ArtifactVersion,
        title: String,
        file: AttachmentData,
        by_edit: bool,
    ) -> Result<String, Refusal> {
        if !valid_id(version.artifact_id.as_str())
            || !valid_id(version.version_id.as_str())
            || title.trim().is_empty()
            || title.len() > 1024
            || file.data.0.len() > MAX_FILE_BYTES
            || file.attachment.size != file.data.0.len() as u64
        {
            return Err(Refusal::Invalid);
        }

        let link = self
            .origin
            .join(&format!("a/{}", version.artifact_id))
            .map_err(|_| Refusal::Unavailable)?
            .to_string();
        let content = Content { host, title, file };
        let (existing, head) = {
            let version = version.clone();
            self.timeline(move |store| {
                Ok((
                    store.artifact_version(&version.artifact_id, &version.version_id)?,
                    store.artifact_head(&version.artifact_id)?,
                ))
            })
            .await
            .map_err(unavailable)?
        };
        if let Some(record) = existing {
            return self.settle(&record, &version, &content, link).await;
        }
        if !version.matches_head(head.as_ref().map(|head| &head.version.version_id)) {
            return Err(Refusal::Conflict);
        }
        if let Some(head) = head.filter(|_| !by_edit) {
            let previous = self
                .read(&head.storage_ref)
                .await
                .map_err(unavailable)?
                .ok_or(Refusal::Unavailable)?;
            if previous.host != content.host || previous.file.session_id != content.file.session_id
            {
                return Err(Refusal::Forbidden);
            }
        }

        // Unique to this attempt, so a competing publication of the same version never
        // overwrites the bytes of the one that wins.
        let storage_ref = format!(
            "{}-{}-{}.json",
            version.artifact_id,
            version.version_id,
            Ulid::generate()
        );
        let location = ObjectPath::from(storage_ref.as_str());
        let bytes = serde_json::to_vec(&content).map_err(|_| Refusal::Invalid)?;
        self.objects
            .put(&location, bytes.into())
            .await
            .map_err(unavailable)?;
        let published_at = Timestamp::now();
        let retain_until = self
            .retention
            .map(|retention| published_at.checked_add(retention))
            .transpose()
            .map_err(unavailable)?;
        let record = StoredArtifactVersion {
            version: version.clone(),
            storage_ref,
            published_at,
            retain_until,
        };
        let outcome = self
            .timeline(move |store| store.publish_artifact_version(&record))
            .await
            // The record may have committed: its bytes stay.
            .map_err(unavailable)?;
        match outcome {
            ArtifactPublication::Published | ArtifactPublication::AlreadyPublished => Ok(link),
            ArtifactPublication::HeadConflict { .. } => {
                self.discard(&location).await;
                Err(Refusal::Conflict)
            }
            ArtifactPublication::VersionConflict => {
                self.discard(&location).await;
                // The same version won meanwhile: an identical retry still succeeds.
                let (artifact, id) = (version.artifact_id.clone(), version.version_id.clone());
                let winner = self
                    .timeline(move |store| store.artifact_version(&artifact, &id))
                    .await
                    .map_err(unavailable)?
                    .ok_or(Refusal::Conflict)?;
                self.settle(&winner, &version, &content, link).await
            }
        }
    }

    /// The answer to publishing `version` with `content` when `record` already holds it.
    async fn settle(
        &self,
        record: &StoredArtifactVersion,
        version: &ArtifactVersion,
        content: &Content,
        link: String,
    ) -> Result<String, Refusal> {
        let committed = self
            .read(&record.storage_ref)
            .await
            .map_err(unavailable)?
            .ok_or(Refusal::Unavailable)?;
        if record.version == *version && committed == *content {
            Ok(link)
        } else {
            Err(Refusal::Conflict)
        }
    }

    /// Deletes the bytes of a publication that lost; left behind if that fails.
    async fn discard(&self, location: &ObjectPath) {
        if let Err(err) = self.objects.delete(location).await {
            warn!(%location, "cannot delete an unpublished artifact's bytes: {err}");
        }
    }

    pub(super) async fn get(
        &self,
        artifact: &str,
        version: Option<&str>,
    ) -> Result<Option<(Content, Vec<StoredArtifactVersion>)>> {
        if !valid_id(artifact) || version.is_some_and(|id| !valid_id(id)) {
            return Ok(None);
        }
        let artifact = ArtifactId::new(artifact);
        let version = version.map(ArtifactVersionId::new);
        let (record, versions) = {
            let (artifact, version) = (artifact.clone(), version.clone());
            self.timeline(move |store| {
                let record = match &version {
                    Some(id) => store.artifact_version(&artifact, id)?,
                    None => store.artifact_head(&artifact)?,
                };
                Ok((record, store.artifact_versions(&artifact)?))
            })
            .await?
        };
        let Some(record) = record else {
            return Ok(None);
        };
        if let Some(content) = self.read(&record.storage_ref).await? {
            return Ok(Some((content, versions)));
        }
        // Retention may have dropped this version since it was looked up.
        let id = record.version.version_id;
        let still = self
            .timeline(move |store| store.artifact_version(&artifact, &id))
            .await?;
        if still.is_some() {
            bail!("artifact {} has no bytes in storage", record.storage_ref);
        }
        Ok(None)
    }

    /// The version id of `artifact`'s head; `None` for an artifact the hub does not hold.
    pub(super) async fn head(&self, artifact: &ArtifactId) -> Result<Option<ArtifactVersionId>> {
        let artifact = artifact.clone();
        Ok(self
            .timeline(move |store| store.artifact_head(&artifact))
            .await?
            .map(|record| record.version.version_id))
    }

    /// `base`'s content and `artifact`'s versions from `base` back, newest first, at most
    /// `limit`, each with its title; `None` when the hub does not hold `base`.
    pub(super) async fn history(
        &self,
        artifact: &ArtifactId,
        base: &ArtifactVersionId,
        limit: usize,
    ) -> Result<Option<(Content, History)>> {
        let (artifact, base) = (artifact.clone(), base.clone());
        let records = self
            .timeline(move |store| {
                Ok(store
                    .artifact_versions(&artifact)?
                    .into_iter()
                    .skip_while(|record| record.version.version_id != base)
                    .take(limit)
                    .collect::<Vec<_>>())
            })
            .await?;
        let mut history = Vec::new();
        let mut content = None;
        for record in records {
            // A version retention dropped meanwhile is left out.
            let Some(read) = self.read(&record.storage_ref).await? else {
                continue;
            };
            history.push((record, read.title.clone()));
            content.get_or_insert(read);
        }
        Ok(content.map(|content| (content, history)))
    }

    /// Every published artifact, as owners manage them, the most recently updated first.
    pub(super) async fn list(&self) -> Result<Vec<PublishedArtifact>> {
        let heads = self.timeline(|store| store.artifact_heads()).await?;
        let refs: Vec<String> = heads
            .iter()
            .map(|(head, _)| head.storage_ref.clone())
            .collect();
        let titles: Vec<Option<String>> = futures_util::stream::iter(refs)
            .map(|storage_ref| async move {
                match self.read(&storage_ref).await {
                    Ok(content) => content.map(|content| content.title),
                    Err(err) => {
                        warn!(%storage_ref, "cannot read an artifact's title: {err:#}");
                        None
                    }
                }
            })
            .buffered(8)
            .collect()
            .await;
        heads
            .into_iter()
            .zip(titles)
            .map(|((head, versions), title)| {
                let url = self
                    .origin
                    .join(&format!("a/{}", head.version.artifact_id))?
                    .to_string();
                Ok(PublishedArtifact {
                    artifact_id: head.version.artifact_id,
                    title,
                    url,
                    latest_version_id: head.version.version_id,
                    versions,
                    updated_at: head.published_at,
                })
            })
            .collect()
    }

    /// Drops every version of `artifact`, so none of its links serve, and then their bytes.
    /// Returns whether it had any.
    pub(super) async fn unpublish(&self, artifact: ArtifactId) -> Result<bool> {
        let removed = self
            .timeline(move |store| store.remove_artifact(&artifact))
            .await?;
        for record in &removed {
            let location = ObjectPath::from(record.storage_ref.as_str());
            match self.objects.delete(&location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(err) => {
                    warn!(%location, "cannot delete an unpublished artifact version's bytes: {err}");
                }
            }
        }
        Ok(!removed.is_empty())
    }

    /// Drops every version whose retention passed at `now`, other than a head, and then
    /// their bytes. Returns how many it dropped.
    pub(super) async fn expire(&self, now: Timestamp) -> Result<usize> {
        let expired = self
            .timeline(move |store| store.expire_artifact_versions(now))
            .await?;
        for record in &expired {
            let location = ObjectPath::from(record.storage_ref.as_str());
            match self.objects.delete(&location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(err) => {
                    warn!(%location, "cannot delete an expired artifact version's bytes: {err}");
                }
            }
        }
        Ok(expired.len())
    }

    /// Expires versions every [`super::PRUNE_EVERY`], from the first tick on, until
    /// `shutdown`; returns at once when every version is kept forever.
    pub(super) async fn retain(self: Arc<Self>, shutdown: CancellationToken) {
        if self.retention.is_none() {
            return;
        }
        let mut every = tokio::time::interval(super::PRUNE_EVERY);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = every.tick() => {}
            }
            match self.expire(Timestamp::now()).await {
                Ok(0) => {}
                Ok(dropped) => info!(
                    versions = dropped,
                    "artifact versions dropped after retention"
                ),
                Err(err) => warn!("cannot drop expired artifact versions: {err:#}"),
            }
        }
    }

    /// Runs `call` on the artifact timeline on the blocking pool.
    async fn timeline<T: Send + 'static>(
        &self,
        call: impl FnOnce(&mut Store) -> herder_store::Result<T> + Send + 'static,
    ) -> Result<T> {
        let timeline = Arc::clone(&self.timeline);
        tokio::task::spawn_blocking(move || {
            let mut store = timeline
                .lock()
                .map_err(|_| anyhow!("artifact store unavailable"))?;
            Ok(call(&mut store)?)
        })
        .await
        .context("the artifact store task panicked")?
    }

    /// The content at `storage_ref`, or `None` if storage has nothing there.
    async fn read(&self, storage_ref: &str) -> Result<Option<Content>> {
        let bytes = match self.objects.get(&ObjectPath::from(storage_ref)).await {
            Ok(found) => found.bytes().await?,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        Ok(Some(
            serde_json::from_slice(&bytes).context("reading artifact content")?,
        ))
    }
}

fn unavailable(err: impl std::fmt::Display) -> Refusal {
    warn!("cannot publish an artifact: {err:#}");
    Refusal::Unavailable
}

pub(super) fn valid_id(id: &str) -> bool {
    Ulid::from_string(id).is_ok_and(|ulid| ulid.to_string() == id)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::SocketAddr;

    use futures_util::StreamExt;
    use herder_protocol::{
        Attachment, AttachmentId, Bytes as FileBytes, FILE_MEDIA_TYPE, SessionId,
    };
    use http_body_util::{BodyExt, Full};
    use hyper::body::Bytes;
    use hyper::{Method, Request, Response, StatusCode};
    use object_store::{local::LocalFileSystem, memory::InMemory};

    use super::*;
    use crate::config::S3Storage;
    use crate::hub::artifact_storage::{self, Credentials};

    fn file(session: &str, text: &str) -> AttachmentData {
        AttachmentData {
            session_id: SessionId::new(session),
            attachment: Attachment {
                attachment_id: AttachmentId::new("attachment"),
                media_type: FILE_MEDIA_TYPE.to_owned(),
                size: text.len() as u64,
                name: Some("index.html".to_owned()),
            },
            data: FileBytes(text.as_bytes().to_vec()),
        }
    }

    fn version(artifact: &ArtifactId, base: Option<&ArtifactVersionId>) -> ArtifactVersion {
        ArtifactVersion {
            artifact_id: artifact.clone(),
            version_id: ArtifactVersionId::new(Ulid::generate().to_string()),
            base_version_id: base.cloned(),
        }
    }

    /// Publishes, reads and expires versions through `objects`, as the hub does.
    async fn publish_read_and_expire(objects: Arc<dyn ObjectStore>) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("db")).unwrap();
        let origin = url::Url::parse("https://web.example.com").unwrap();
        let artifacts = Artifacts::open(tmp.path(), Arc::clone(&objects), origin, Some(1)).unwrap();
        let host = HostId::new("host");
        let artifact = ArtifactId::new(Ulid::generate().to_string());
        let link = format!("https://web.example.com/a/{artifact}");

        let first = version(&artifact, None);
        let publish = |version: &ArtifactVersion, host: &HostId, session: &str, text: &str| {
            artifacts.publish(
                host.clone(),
                version.clone(),
                "Title".to_owned(),
                file(session, text),
                false,
            )
        };
        assert_eq!(publish(&first, &host, "s", "one").await, Ok(link.clone()));
        // An exact retry succeeds; the same version with other content does not.
        assert_eq!(publish(&first, &host, "s", "one").await, Ok(link.clone()));
        assert_eq!(
            publish(&first, &host, "s", "changed").await,
            Err(Refusal::Conflict)
        );
        let second = version(&artifact, Some(&first.version_id));
        assert_eq!(
            publish(&second, &HostId::new("other"), "s", "two").await,
            Err(Refusal::Forbidden)
        );
        assert_eq!(publish(&second, &host, "s", "two").await, Ok(link.clone()));
        assert_eq!(
            publish(
                &version(&artifact, Some(&first.version_id)),
                &host,
                "s",
                "stale"
            )
            .await,
            Err(Refusal::Conflict)
        );

        let (latest, versions) = artifacts
            .get(artifact.as_str(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.file.data.0, b"two");
        assert_eq!(versions.len(), 2);
        let (exact, _) = artifacts
            .get(artifact.as_str(), Some(first.version_id.as_str()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exact.file.data.0, b"one");

        let now = Timestamp::now();
        assert_eq!(artifacts.expire(now).await.unwrap(), 0);
        let later = now
            .checked_add(Duration::from_secs(2 * 24 * 60 * 60))
            .unwrap();
        assert_eq!(artifacts.expire(later).await.unwrap(), 1);
        // The head stays, though its own time passed too; every version listed is readable.
        assert!(
            artifacts
                .get(artifact.as_str(), Some(first.version_id.as_str()))
                .await
                .unwrap()
                .is_none()
        );
        let (latest, remaining) = artifacts
            .get(artifact.as_str(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(latest.file.data.0, b"two");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].version.version_id, second.version_id);
        let expired = &versions[1];
        assert_eq!(expired.version.version_id, first.version_id);
        let gone = objects
            .get(&ObjectPath::from(expired.storage_ref.as_str()))
            .await;
        assert!(
            matches!(gone, Err(object_store::Error::NotFound { .. })),
            "{gone:?}"
        );
        assert_eq!(artifacts.expire(later).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn disk_storage_publishes_reads_and_expires() {
        let tmp = tempfile::tempdir().unwrap();
        let objects =
            artifact_storage::open(&crate::config::ArtifactStorage::Disk, tmp.path()).unwrap();
        publish_read_and_expire(Arc::clone(&objects)).await;
        let stored: Vec<_> = objects.list(None).collect().await;
        assert_eq!(stored.len(), 1);
        assert!(
            tmp.path()
                .join("artifacts")
                .join(stored[0].as_ref().unwrap().location.as_ref())
                .is_file()
        );
    }

    #[tokio::test]
    async fn memory_storage_publishes_reads_and_expires() {
        publish_read_and_expire(Arc::new(InMemory::new())).await;
    }

    #[tokio::test]
    async fn versions_written_before_storage_was_abstracted_stay_readable() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("db")).unwrap();
        let artifact = ArtifactId::new(Ulid::generate().to_string());
        let first = version(&artifact, None);
        let content = Content {
            host: HostId::new("host"),
            title: "Title".to_owned(),
            file: file("s", "old"),
        };
        let storage_ref = format!("{}-{}.json", artifact, first.version_id);
        std::fs::create_dir(tmp.path().join("artifacts")).unwrap();
        std::fs::write(
            tmp.path().join("artifacts").join(&storage_ref),
            serde_json::to_vec(&content).unwrap(),
        )
        .unwrap();
        let mut store = Store::open(tmp.path().join("db/artifacts.db")).unwrap();
        store
            .publish_artifact_version(&StoredArtifactVersion {
                version: first,
                storage_ref,
                published_at: Timestamp::now(),
                retain_until: None,
            })
            .unwrap();
        drop(store);
        let objects =
            Arc::new(LocalFileSystem::new_with_prefix(tmp.path().join("artifacts")).unwrap());
        let artifacts = Artifacts::open(
            tmp.path(),
            objects,
            url::Url::parse("https://web.example.com").unwrap(),
            None,
        )
        .unwrap();
        let (read, _) = artifacts
            .get(artifact.as_str(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read, content);
    }

    /// A bucket that answers S3's object requests over plain HTTP, path-style.
    #[derive(Clone, Default)]
    struct FakeS3 {
        objects: Arc<Mutex<HashMap<String, Bytes>>>,
        authorizations: Arc<Mutex<Vec<String>>>,
    }

    impl FakeS3 {
        async fn start(&self, shutdown: CancellationToken) -> SocketAddr {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let fake = self.clone();
            tokio::spawn(async move {
                loop {
                    let stream = tokio::select! {
                        () = shutdown.cancelled() => return,
                        accepted = listener.accept() => accepted.unwrap().0,
                    };
                    let fake = fake.clone();
                    tokio::spawn(
                        hyper::server::conn::http1::Builder::new().serve_connection(
                            hyper_util::rt::TokioIo::new(stream),
                            hyper::service::service_fn(move |request| {
                                let fake = fake.clone();
                                async move {
                                    Ok::<_, std::convert::Infallible>(fake.answer(request).await)
                                }
                            }),
                        ),
                    );
                }
            });
            addr
        }

        async fn answer(&self, request: Request<hyper::body::Incoming>) -> Response<Full<Bytes>> {
            let authorization = request
                .headers()
                .get(hyper::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            self.authorizations.lock().unwrap().push(authorization);
            let method = request.method().clone();
            let Some(key) = request
                .uri()
                .path()
                .strip_prefix("/artifacts/")
                .map(str::to_owned)
            else {
                return status(StatusCode::NOT_FOUND);
            };
            let body = request.into_body().collect().await.unwrap().to_bytes();
            let mut objects = self.objects.lock().unwrap();
            match method {
                Method::PUT => {
                    objects.insert(key, body);
                    Response::builder()
                        .header(hyper::header::ETAG, "\"1\"")
                        .body(Full::default())
                        .unwrap()
                }
                Method::GET => match objects.get(&key) {
                    Some(bytes) => Response::builder()
                        .header(hyper::header::ETAG, "\"1\"")
                        .header(
                            hyper::header::LAST_MODIFIED,
                            "Tue, 08 Dec 2026 10:00:00 GMT",
                        )
                        .header(hyper::header::CONTENT_LENGTH, bytes.len())
                        .body(Full::new(bytes.clone()))
                        .unwrap(),
                    None => Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::new(Bytes::from_static(
                            b"<Error><Code>NoSuchKey</Code></Error>",
                        )))
                        .unwrap(),
                },
                Method::DELETE => {
                    objects.remove(&key);
                    status(StatusCode::NO_CONTENT)
                }
                _ => status(StatusCode::NOT_IMPLEMENTED),
            }
        }
    }

    fn status(code: StatusCode) -> Response<Full<Bytes>> {
        Response::builder()
            .status(code)
            .body(Full::default())
            .unwrap()
    }

    #[tokio::test]
    async fn s3_storage_signs_its_requests_and_publishes_reads_and_expires() {
        let fake = FakeS3::default();
        let shutdown = CancellationToken::new();
        let addr = fake.start(shutdown.clone()).await;
        let bucket = S3Storage {
            bucket: "artifacts".to_owned(),
            endpoint: Some(url::Url::parse(&format!("http://{addr}/")).unwrap()),
            region: Some("auto".to_owned()),
            path_style: true,
        };
        let objects = artifact_storage::s3(
            &bucket,
            Credentials {
                access_key_id: "fake-access-key".to_owned(),
                secret_access_key: "fake-secret-key".to_owned(),
            },
        )
        .unwrap();
        publish_read_and_expire(objects).await;

        assert_eq!(fake.objects.lock().unwrap().len(), 1);
        let authorizations = fake.authorizations.lock().unwrap();
        assert!(!authorizations.is_empty());
        for authorization in authorizations.iter() {
            assert!(
                authorization.starts_with("AWS4-HMAC-SHA256 Credential=fake-access-key/")
                    && authorization.contains("/auto/s3/aws4_request")
                    && !authorization.contains("fake-secret-key"),
                "{authorization}"
            );
        }
        shutdown.cancel();
    }
}
