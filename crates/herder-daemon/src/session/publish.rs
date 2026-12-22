//! `publish`: an agent shows an artifact of its work, a screenshot, recording, page, log or
//! any other file, in its thread, with a public link that opens anywhere.
//!
//! The daemon reads the file, or takes the page, and keeps it with the session's attachments
//! ([`super::attachments`]), so clients render it from `get_attachment` whatever the link does.
//! When the session's project permits public links, a [`Publisher`] uploads it first for
//! its public link; a failed upload fails the call, keeping nothing. The session's journal
//! records `artifact_published` with the file and the link: clients render that event, for
//! every provider alike, and the hub and forks copy the file as they do a prompt's.

use std::fs::File;
use std::future::Future;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::pin::Pin;

use herder_protocol::{
    Attachment, AttachmentId, Bytes, EventBody, FILE_MEDIA_TYPE, MAX_FILE_BYTES, SessionId,
    Timestamp,
};
use herder_tasktools::{ErrorCode, PublishInput, PublishOutput, ToolError};
use nix::fcntl::OFlag;

use super::{SessionManager, attachments};

/// Most bytes an artifact may have: as many as a prompt's file, so a client fetches it in one
/// message.
pub const MAX_ARTIFACT_BYTES: usize = MAX_FILE_BYTES;

/// A public link to an uploaded artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Opens the artifact for anyone who has it.
    pub url: String,
    /// When the link stops working; `None` when it never does.
    pub expires_at: Option<Timestamp>,
}

/// What [`Publisher::upload`] returns: the link, or why there is none, for the agent.
pub type UploadFuture = Pin<Box<dyn Future<Output = Result<Link, String>> + Send>>;

/// Where artifacts are uploaded for their public links.
pub trait Publisher: Send + Sync {
    /// Uploads the file `name`, of media type `media_type`, holding `data`.
    fn upload(&self, name: String, media_type: &'static str, data: Bytes) -> UploadFuture;
}

/// The media type of a file named `name`, by its extension; clients pick how to render an
/// artifact the same way.
pub fn media_type(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("html" | "htm") => "text/html",
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("diff" | "patch") => "text/x-diff",
        Some("txt" | "log") => "text/plain",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// The file name an HTML page titled `title` is kept under.
fn page_name(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.chars().take(60).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "page.html".to_owned()
    } else {
        format!("{slug}.html")
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::InvalidArguments, message)
}

fn internal(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::Internal, message)
}

fn upload_failed(message: String) -> ToolError {
    ToolError::new(ErrorCode::UploadFailed, message)
}

impl SessionManager {
    /// `publish` for `caller`.
    pub(crate) async fn publish(
        &self,
        caller: SessionId,
        input: PublishInput,
    ) -> Result<PublishOutput, ToolError> {
        let title = input.title.trim();
        if title.is_empty() {
            return Err(invalid(
                "`title` is empty; pass a short label for the artifact",
            ));
        }
        let session = self
            .inner
            .journal
            .session(caller.clone())
            .await
            .map_err(|err| internal(format!("{err:#}")))?
            .ok_or_else(|| internal(format!("the calling session {caller} does not exist")))?;
        let (name, data) = match (input.path, input.html) {
            (Some(path), None) => {
                let worktree = session.worktree;
                tokio::task::spawn_blocking(move || read(Path::new(&worktree), Path::new(&path)))
                    .await
                    .map_err(|err| internal(format!("reading the artifact stopped: {err}")))??
            }
            (None, Some(html)) if html.trim().is_empty() => {
                return Err(invalid("`html` is empty; pass a complete HTML document"));
            }
            (None, Some(html)) => (page_name(title), html.into_bytes()),
            _ => return Err(invalid("pass exactly one of `path` and `html`")),
        };
        let data = crate::artifact_web::prepare_file(&name, data).map_err(invalid)?;
        if data.len() > MAX_ARTIFACT_BYTES {
            return Err(invalid(format!(
                "the artifact is {} bytes, over the 10 MiB limit ({MAX_ARTIFACT_BYTES} bytes); \
                 shorten, downscale or compress it",
                data.len()
            )));
        }
        let data = Bytes(data);
        let attachment = Attachment {
            attachment_id: AttachmentId::new(ulid::Ulid::generate().to_string()),
            media_type: FILE_MEDIA_TYPE.to_owned(),
            size: data.0.len() as u64,
            name: Some(name.clone()),
        };
        let mut version = None;
        let mut link = None;
        // An editing session publishes the artifact it edits, which is public already.
        let editing = self
            .artifact_edits()
            .and_then(|edits| edits.of_session(&caller));
        if editing.is_some() || self.inner.allows_public_artifacts(&session.repo).await {
            if let Some(publisher) = self.inner.publisher.get().filter(|_| editing.is_none()) {
                let upload = publisher.upload(name.clone(), media_type(&name), data.clone());
                link = Some(upload.await.map_err(upload_failed)?);
            } else {
                let artifact = input
                    .artifact
                    .as_deref()
                    .or(editing.as_ref().map(|edit| edit.artifact_id.as_str()));
                let (artifact_id, base_version_id) = match artifact {
                    Some(artifact) => {
                        self.artifact_head(&caller, artifact, editing.as_ref())
                            .await?
                    }
                    None => (
                        herder_protocol::ArtifactId::new(ulid::Ulid::generate().to_string()),
                        None,
                    ),
                };
                let candidate = herder_protocol::ArtifactVersion {
                    artifact_id,
                    version_id: herder_protocol::ArtifactVersionId::new(
                        ulid::Ulid::generate().to_string(),
                    ),
                    base_version_id,
                };
                if let Some(url) = self
                    .hub_publications()
                    .publish(
                        candidate.clone(),
                        title.to_owned(),
                        herder_protocol::AttachmentData {
                            session_id: caller.clone(),
                            attachment: attachment.clone(),
                            data: data.clone(),
                        },
                        editing.map(|edit| edit.edit_id),
                    )
                    .await
                    .map_err(upload_failed)?
                {
                    version = Some(candidate);
                    link = Some(Link {
                        url,
                        expires_at: None,
                    });
                }
            }
        }
        attachments::keep(
            &self.inner.attachments,
            &caller,
            vec![(attachment.clone(), data)],
        )
        .await
        .map_err(|err| internal(err.message))?;
        let (url, expires_at) = link.map_or((None, None), |link| (Some(link.url), link.expires_at));
        let artifact = version
            .as_ref()
            .map(|version| version.artifact_id.as_str().to_owned());
        let body = EventBody::ArtifactPublished {
            title: title.to_owned(),
            attachment,
            version,
            url: url.clone(),
            expires_at,
        };
        self.inner
            .journal
            .record(caller, None, body)
            .await
            .map_err(|err| internal(format!("{err:#}")))?;
        Ok(PublishOutput {
            url,
            expires_at,
            artifact,
        })
    }
}

impl SessionManager {
    /// `artifact` and the version `caller` last published of it, which the next version must
    /// build on; for the artifact an editing session edits, its edit's base until it published
    /// one.
    async fn artifact_head(
        &self,
        caller: &SessionId,
        artifact: &str,
        editing: Option<&super::artifact_edit::EditingSession>,
    ) -> Result<
        (
            herder_protocol::ArtifactId,
            Option<herder_protocol::ArtifactVersionId>,
        ),
        ToolError,
    > {
        let events = self
            .inner
            .journal
            .all(caller.clone())
            .await
            .map_err(|err| internal(format!("{err:#}")))?;
        events
            .iter()
            .rev()
            .find_map(|event| match &event.body {
                EventBody::ArtifactPublished {
                    version: Some(version),
                    ..
                } if version.artifact_id.as_str() == artifact => Some((
                    version.artifact_id.clone(),
                    Some(version.version_id.clone()),
                )),
                _ => None,
            })
            .or_else(|| {
                editing
                    .filter(|edit| edit.artifact_id.as_str() == artifact)
                    .map(|edit| (edit.artifact_id.clone(), Some(edit.base_version_id.clone())))
            })
            .ok_or_else(|| {
                invalid(format!(
                    "this session published no artifact `{artifact}`; pass the `artifact` an \
                     earlier `publish` here returned, or omit it to publish a new artifact"
                ))
            })
    }
}

/// Read a regular file, keeping its requested display name.
fn read(worktree: &Path, path: &Path) -> Result<(String, Vec<u8>), ToolError> {
    let shown = path.display();
    let cannot_read = |err: io::Error| invalid(format!("cannot read {shown}: {err}"));
    let target = worktree.join(path);
    if !target.metadata().map_err(cannot_read)?.is_file() {
        return Err(invalid(format!("{shown} is not a file")));
    }
    // A replacement FIFO must not block the worker between the two metadata checks.
    let file = File::options()
        .read(true)
        .custom_flags((OFlag::O_NONBLOCK | OFlag::O_NOCTTY).bits())
        .open(target)
        .map_err(cannot_read)?;
    let metadata = file.metadata().map_err(cannot_read)?;
    if !metadata.is_file() {
        return Err(invalid(format!("{shown} is not a file")));
    }
    if metadata.len() > MAX_ARTIFACT_BYTES as u64 {
        return Err(invalid(format!(
            "{shown} is {} bytes, over the 10 MiB limit ({MAX_ARTIFACT_BYTES} bytes); shorten, \
             downscale or compress it",
            metadata.len()
        )));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| invalid(format!("{shown} names no file")))?;
    let mut data = Vec::new();
    file.take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(cannot_read)?;
    Ok((name, data))
}

impl super::Inner {
    /// Only a known project with current public settings can publish externally.
    async fn allows_public_artifacts(&self, repo: &str) -> bool {
        let Some((host, overrides)) = self.projects.get().cloned() else {
            return false;
        };
        let Some(project) = self.journal.projects().of_repo(repo).cloned() else {
            return false;
        };
        if project.private_artifacts {
            return false;
        }
        let repo = std::path::PathBuf::from(repo);
        tokio::task::spawn_blocking(move || {
            overrides.allows_public_artifacts(&host, &repo, &project)
        })
        .await
        .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn media_types_follow_the_extension() {
        assert_eq!(media_type("shot.PNG"), "image/png");
        assert_eq!(media_type("flow.mov"), "video/quicktime");
        assert_eq!(media_type("report.html"), "text/html");
        assert_eq!(media_type("test.log"), "text/plain");
        assert_eq!(media_type("Makefile"), "application/octet-stream");
    }

    #[test]
    fn pages_are_named_after_their_title() {
        assert_eq!(
            page_name("Request latency, by endpoint"),
            "request-latency-by-endpoint.html"
        );
        assert_eq!(page_name("  ✓  "), "page.html");
        assert_eq!(page_name(&"a".repeat(100)).len(), 65);
        assert_eq!(
            page_name(&format!("{} b", "a".repeat(59))),
            format!("{}.html", "a".repeat(59))
        );
    }
}
