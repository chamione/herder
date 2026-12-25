//! Cloning a repository onto the host, for `clone_project`. git authenticates as the host's
//! user does, with its SSH keys or credential helpers (`gh auth setup-git`, say); herder never
//! sees a credential.
//!
//! A host just set up often lacks what a clone needs ([`crate::needs`]): the clone checks first
//! and says which, rather than relaying git's stderr. A GitHub repository named by its SSH URL
//! is cloned over HTTPS when GitHub does not take the host's SSH key, as on a new Mac: with
//! `gh`'s credentials when the host has `gh`, kept in the clone's config for its pushes, else
//! as anyone, which a public repository takes. Both URLs name the same project.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use herder_protocol::{ErrorCode, ErrorInfo};

use crate::skills::{redact, redact_in};

/// How long a clone may take before it is given up.
const TIMEOUT: Duration = Duration::from_secs(600);

/// Clones `url` into `into`, a folder that must not exist yet. A clone that fails leaves
/// nothing behind.
pub(crate) async fn clone(url: &str, into: &Path) -> Result<(), ErrorInfo> {
    let url = git_url(url.trim());
    if url.is_empty() {
        return Err(error(
            ErrorCode::BadRequest,
            "the repository needs a git URL",
        ));
    }
    // Held until this returns: of two clones into one folder at once, the second is refused
    // here, and never removes the first's as its own failure.
    let _taken = Taken::new(into).ok_or_else(|| {
        error(
            ErrorCode::Conflict,
            format!("{} is being cloned already", into.display()),
        )
    })?;
    if into.symlink_metadata().is_ok() {
        return Err(error(
            ErrorCode::Conflict,
            format!("{} exists already", into.display()),
        ));
    }
    if let Err(why) = crate::needs::developer_tools().await {
        return Err(error(
            ErrorCode::NeedsDeveloperTools,
            format!("cannot clone {}: {why}", redact(&url)),
        ));
    }
    // Over HTTPS when GitHub does not take this host's SSH key.
    let (url, over_https) = match github_https(&url) {
        Some(https) if !crate::needs::github_ssh().await => (https, true),
        _ => (url, false),
    };
    let Some(parent) = into.parent() else {
        return Err(error(
            ErrorCode::BadRequest,
            format!("cannot clone into {}", into.display()),
        ));
    };
    tokio::fs::create_dir_all(parent).await.map_err(|err| {
        error(
            ErrorCode::BadRequest,
            format!("cannot create {}: {err}", parent.display()),
        )
    })?;
    let mut args = vec![OsStr::new("clone"), OsStr::new("--quiet")];
    if url.starts_with("https://github.com/") && crate::needs::has_gh() {
        args.extend([OsStr::new("--config"), OsStr::new(GH_HELPER)]);
    }
    args.extend([OsStr::new("--"), OsStr::new(&url), into.as_os_str()]);
    let run = crate::worktree::command(parent, args)
        // Fail rather than wait on a password prompt nobody sees.
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();
    let failed = match tokio::time::timeout(TIMEOUT, run).await {
        Ok(Ok(output)) if output.status.success() => return Ok(()),
        Ok(Ok(output)) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        Ok(Err(err)) => format!("running git: {err}"),
        Err(_) => format!("git did not finish within {} s", TIMEOUT.as_secs()),
    };
    if let Err(err) = tokio::fs::remove_dir_all(into).await
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("cannot remove the failed clone {}: {err}", into.display());
    }
    // Refused over HTTPS too: the host has no way into GitHub that git can use.
    let code = if over_https {
        ErrorCode::NeedsGithub
    } else {
        ErrorCode::BadRequest
    };
    Err(error(
        code,
        format!(
            "cannot clone {}: {}",
            redact(&url),
            redact_in(&failed, &url)
        ),
    ))
}

/// The folders clones are running into.
static CLONING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// A folder in [`CLONING`], until dropped.
struct Taken<'a>(&'a Path);

impl<'a> Taken<'a> {
    /// `None` while a clone runs into `folder`.
    fn new(folder: &'a Path) -> Option<Self> {
        let mut cloning = CLONING.lock().unwrap_or_else(PoisonError::into_inner);
        // Built only when taken: dropping one releases the folder.
        cloning.insert(folder.to_owned()).then(|| Self(folder))
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let mut cloning = CLONING.lock().unwrap_or_else(PoisonError::into_inner);
        cloning.remove(self.0);
    }
}

/// `gh`'s credentials for GitHub over HTTPS, set in a clone's config.
const GH_HELPER: &str = "credential.https://github.com.helper=!gh auth git-credential";

/// The HTTPS URL of the GitHub repository `url` names over SSH, `git@github.com:org/repo.git`
/// or `ssh://git@github.com/org/repo`; `None` for any other URL.
fn github_https(url: &str) -> Option<String> {
    let path = url.strip_prefix("git@github.com:").or_else(|| {
        let rest = url.strip_prefix("ssh://git@github.com")?;
        rest.strip_prefix(":22/").or_else(|| rest.strip_prefix('/'))
    })?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    (!owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
        .then(|| format!("https://github.com/{owner}/{repo}.git"))
}

/// The folder in `dir` a clone of `url` goes into when none is given: one named after the
/// repository, as `~/Projects/herder` for `git@github.com:herder-sh/herder.git`. `None` when
/// the URL names no repository, or one whose name would leave `dir` or hide the clone.
pub(crate) fn folder(dir: &Path, url: &str) -> Option<PathBuf> {
    let url = git_url(url.trim());
    let name = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .map(|name| name.strip_suffix(".git").unwrap_or(name))
        .filter(|name| !name.is_empty() && !name.starts_with('.'))?;
    Some(dir.join(name))
}

/// `url` without the password a `scheme://user:password@host/...` URL may carry, which is
/// never listed nor sent to another host.
pub(crate) fn without_password(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    match authority.rsplit_once('@') {
        Some((user, host)) => {
            let user = user.split_once(':').map_or(user, |(user, _)| user);
            format!("{scheme}://{user}@{host}{path}")
        }
        None => url.to_owned(),
    }
}

/// The git URL `url` names: GitHub's for `owner/repo`, else `url` itself.
fn git_url(url: &str) -> String {
    let shorthand = url.split_once('/').filter(|(owner, repo)| {
        let name = |part: &str| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        name(owner) && name(repo)
    });
    match shorthand {
        Some((owner, repo)) => {
            let repo = repo.strip_suffix(".git").unwrap_or(repo);
            format!("https://github.com/{owner}/{repo}.git")
        }
        None => url.to_owned(),
    }
}

fn error(code: ErrorCode, message: impl Into<String>) -> ErrorInfo {
    ErrorInfo {
        code,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use herder_protocol::ErrorCode;

    use super::{clone, folder, git_url, github_https, without_password};

    #[test]
    fn a_github_ssh_url_has_an_https_one_to_fall_back_to() {
        for url in [
            "git@github.com:herder-sh/herder.git",
            "git@github.com:herder-sh/herder",
            "ssh://git@github.com/herder-sh/herder.git",
            "ssh://git@github.com:22/herder-sh/herder/",
        ] {
            assert_eq!(
                github_https(url).as_deref(),
                Some("https://github.com/herder-sh/herder.git"),
                "{url}"
            );
        }
        for url in [
            "https://github.com/herder-sh/herder.git",
            "git@gitlab.com:team/app.git",
            "git@github.com:herder-sh",
            "git@github.com:a/b/c",
            "/srv/git/app",
        ] {
            assert_eq!(github_https(url), None, "{url}");
        }
    }

    #[tokio::test]
    async fn of_two_clones_into_one_folder_at_once_one_is_refused_and_the_other_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream.git");
        let init = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare"])
            .arg(&upstream)
            .status()
            .unwrap();
        assert!(init.success());
        let url = upstream.to_str().unwrap();
        let into = tmp.path().join("clone");
        let (one, other) = tokio::join!(clone(url, &into), clone(url, &into));
        let refused = match (one, other) {
            (Ok(()), Err(refused)) | (Err(refused), Ok(())) => refused,
            both => panic!("expected one clone: {both:?}"),
        };
        assert_eq!(refused.code, ErrorCode::Conflict, "{}", refused.message);
        assert!(into.join(".git").is_dir());
    }

    #[test]
    fn a_clone_goes_into_the_projects_dir_under_the_repositorys_name() {
        let dir = Path::new("/home/dev/Projects");
        for url in [
            "git@github.com:herder-sh/herder.git",
            "https://github.com/herder-sh/herder/",
            "herder-sh/herder",
            " ssh://git@host:22/team/herder.git ",
        ] {
            assert_eq!(folder(dir, url), Some(dir.join("herder")), "{url}");
        }
        for url in [
            "",
            "https://github.com/org/..",
            "git@github.com:org/.hidden",
        ] {
            assert_eq!(folder(dir, url), None, "{url}");
        }
    }

    #[test]
    fn listed_remotes_keep_their_user_but_never_a_password() {
        for (url, listed) in [
            (
                "https://me:ghp_secret@github.com/org/repo.git",
                "https://me@github.com/org/repo.git",
            ),
            (
                "ssh://git@github.com:22/org/repo",
                "ssh://git@github.com:22/org/repo",
            ),
            ("git@github.com:org/repo.git", "git@github.com:org/repo.git"),
            ("https://github.com/org/repo", "https://github.com/org/repo"),
        ] {
            assert_eq!(without_password(url), listed);
        }
    }

    #[test]
    fn owner_slash_repo_names_a_github_repository() {
        assert_eq!(
            git_url("herder-sh/herder"),
            "https://github.com/herder-sh/herder.git"
        );
        assert_eq!(
            git_url("herder-sh/herder.git"),
            "https://github.com/herder-sh/herder.git"
        );
        for url in [
            "git@github.com:herder-sh/herder.git",
            "https://github.com/herder-sh/herder",
            "/srv/git/app",
            "../app",
            "a/b/c",
        ] {
            assert_eq!(git_url(url), url);
        }
    }
}
