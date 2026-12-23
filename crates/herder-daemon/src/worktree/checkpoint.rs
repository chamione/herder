//! Code checkpoints: after every turn, the session's worktree as it is, committed under
//! `refs/herder/<session>/<turn>`.
//!
//! # The snapshot
//!
//! A checkpoint is a commit parented on the worktree's `HEAD` whose tree is every file
//! `git add -A` would stage: tracked files as they are on disk, plus untracked files that
//! `.gitignore` does not ignore. It is built in a temporary index seeded from the worktree's
//! own, so the user's index, `HEAD` and branches never change. Paths matching [`DENY`] are
//! left out even when tracked or not ignored, in any directory: `.env`, `.env.*`, `*.pem`,
//! `*.key`, `id_rsa*`, `.npmrc`, `.pypirc`, `credentials.json` and `*.p12`. Commits are made by
//! `herder <herder@localhost>`, unsigned, without the `Herder-Session` trailer: they are no
//! one's work on a branch.
//!
//! Every git command runs with `core.hooksPath=/dev/null`, so neither the user's hooks nor
//! the session's own (see [`crate::prs`]) see checkpoints: no `pre-push` report, no
//! `reference-transaction` or `post-index-change` hooks.
//!
//! # Refs
//!
//! Turn ids are ULIDs, so a session's refs sort in turn order; only its latest [`KEEP`] are
//! kept. The refs live in the repository, outside `refs/heads`, and outlive the worktree.
//!
//! # Publishing
//!
//! Once a checkpoint is made, the session's refs are pushed to `origin` in the background as
//! `refs/herder/<session>/*`, with `--prune` so the remote keeps the same latest [`KEEP`].
//! Nothing else is pushed and nothing is forced. When the repository has no `origin`, or the
//! push fails, the checkpoint is written as a git bundle to
//! `<data_dir>/checkpoints/<session>/<turn>.bundle` instead, leaving out commits already on a
//! remote-tracking branch; the latest [`KEEP`] bundles are kept.
//!
//! A host forking the session reads its own refs ([`latest`]) when the session ran there, and
//! else fetches the pushed refs from `origin` ([`fetch_latest`]); bundles stay on the host
//! that wrote them.
//!
//! # Runs of the hub's work
//!
//! A run the hub handed this host (`crate::session::hub_work`) is also checkpointed while its
//! turn runs, as one commit force-pushed to `origin` as [`run_ref`] ([`push_run`]), replacing
//! the last. The host that takes the run over fetches it ([`fetch_run`]) and continues in a
//! worktree restored from it.
//!
//! # Spawn checkpoints
//!
//! A session that spawns a child on another machine first commits its worktree the same way
//! as `refs/herder/<session>/spawn-<child>` and pushes that ref to `origin`, waiting for it
//! ([`push_spawn`]); the child's host fetches it ([`fetch_spawn`]) and starts the child's
//! worktree from it. Spawn refs are not turn checkpoints: they are never pruned, and
//! [`latest`] passes them over.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use herder_protocol::{RunId, SessionId, TurnId};
use tokio::sync::Mutex;

use super::{Error, command};

/// Paths never checkpointed, in any directory, whether or not git ignores them: files that
/// usually hold secrets.
pub const DENY: &[&str] = &[
    ".env",
    ".env.*",
    "*.pem",
    "*.key",
    "id_rsa*",
    ".npmrc",
    ".pypirc",
    "credentials.json",
    "*.p12",
];

/// How many checkpoints, refs and bundles each, a session keeps.
pub const KEEP: usize = 20;

/// How long a push may take before the checkpoint is bundled instead.
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(120);

/// Where checkpoints go and how many are kept.
#[derive(Clone, Debug)]
pub struct Config {
    /// `<data_dir>/checkpoints`: bundles and temporary indexes, one directory per session.
    pub dir: PathBuf,
    /// Checkpoints kept per session.
    pub keep: usize,
    /// How long a push may take.
    pub push_timeout: Duration,
}

/// Where a checkpoint was published.
#[derive(Debug, PartialEq, Eq)]
pub enum Published {
    /// Pushed to `origin`.
    Pushed,
    /// Written as a bundle at this path.
    Bundled(PathBuf),
}

/// The ref of `session_id`'s checkpoint after `turn_id`.
pub fn ref_name(session_id: &SessionId, turn_id: &TurnId) -> String {
    format!("refs/herder/{session_id}/{turn_id}")
}

/// Commits the worktree at `worktree` as `session_id`'s checkpoint after `turn_id` and prunes
/// the session's older ones; returns the checkpoint's ref.
pub async fn snapshot(
    config: &Config,
    worktree: &Path,
    session_id: &SessionId,
    turn_id: &TurnId,
) -> Result<String, Error> {
    let dir = config.dir.join(session_id.as_str());
    create_private_dir(&dir).await?;
    let index = dir.join(format!("index-{turn_id}"));
    let tree = write_tree(worktree, &index).await;
    // Best effort: a leftover index is overwritten next time.
    let _ = tokio::fs::remove_file(&index).await;
    let commit = commit(
        worktree,
        tree?,
        head(worktree).await,
        format!("herder checkpoint\n\nSession: {session_id}\nTurn: {turn_id}"),
    )
    .await?;
    let name = ref_name(session_id, turn_id);
    git(worktree, ["update-ref", &name, &commit]).await?;
    let refs = refs(worktree, session_id).await?;
    for old in &refs[..refs.len().saturating_sub(config.keep)] {
        git(worktree, ["update-ref", "-d", old]).await?;
    }
    Ok(name)
}

/// Pushes `session_id`'s checkpoints to `origin`, or bundles its checkpoint after `turn_id`
/// when it cannot. Its checkpoints for children on other machines are left to
/// [`push_spawn`]: pushing one here too races that push, and `origin` refuses one of them.
pub async fn publish(
    config: &Config,
    worktree: &Path,
    session_id: &SessionId,
    turn_id: &TurnId,
) -> Result<Published, Error> {
    if git(worktree, ["remote", "get-url", "origin"]).await.is_ok() {
        let refspec = format!("refs/herder/{session_id}/*:refs/herder/{session_id}/*");
        let spawns = format!("^refs/herder/{session_id}/spawn-*");
        let env = [("GIT_TERMINAL_PROMPT", OsStr::new("0"))];
        let push = run(
            worktree,
            [
                "push",
                "--no-verify",
                "--prune",
                "--quiet",
                "origin",
                &refspec,
                &spawns,
            ],
            &env,
        );
        match tokio::time::timeout(config.push_timeout, push).await {
            Ok(Ok(_)) => return Ok(Published::Pushed),
            Ok(Err(err)) => {
                tracing::warn!(%session_id, "cannot push checkpoints, bundling: {err}");
            }
            Err(_) => tracing::warn!(%session_id, "pushing checkpoints timed out, bundling"),
        }
    }
    bundle(config, worktree, session_id, turn_id)
        .await
        .map(Published::Bundled)
}

/// Fetches `session_id`'s checkpoint refs from `repo`'s `origin`, as another host pushed them,
/// within `timeout`; returns the latest, or `None` when the repository has no `origin` or
/// `origin` has none. Bundles stay on the host that wrote them and are not looked for.
pub async fn fetch_latest(
    repo: &Path,
    session_id: &SessionId,
    timeout: Duration,
) -> Result<Option<String>, Error> {
    if git(repo, ["remote", "get-url", "origin"]).await.is_err() {
        return Ok(None);
    }
    let refspec = format!("+refs/herder/{session_id}/*:refs/herder/{session_id}/*");
    let env = [("GIT_TERMINAL_PROMPT", OsStr::new("0"))];
    let fetch = run(
        repo,
        ["fetch", "--quiet", "--no-tags", "origin", &refspec],
        &env,
    );
    tokio::time::timeout(timeout, fetch)
        .await
        .map_err(|_| Error::Git(format!("fetching from origin took over {timeout:?}")))??;
    Ok(refs(repo, session_id).await?.pop())
}

/// The latest of `session_id`'s checkpoint refs `repo` has itself, as the session's host
/// made them.
pub async fn latest(repo: &Path, session_id: &SessionId) -> Result<Option<String>, Error> {
    Ok(refs(repo, session_id).await?.pop())
}

async fn bundle(
    config: &Config,
    worktree: &Path,
    session_id: &SessionId,
    turn_id: &TurnId,
) -> Result<PathBuf, Error> {
    let dir = config.dir.join(session_id.as_str());
    create_private_dir(&dir).await?;
    let path = dir.join(format!("{turn_id}.bundle"));
    git(
        worktree,
        [
            OsStr::new("bundle"),
            OsStr::new("create"),
            OsStr::new("--quiet"),
            path.as_os_str(),
            OsStr::new(&ref_name(session_id, turn_id)),
            OsStr::new("--not"),
            OsStr::new("--remotes"),
        ],
    )
    .await?;
    let read = dir.clone();
    let mut bundles = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<PathBuf>> {
        let mut bundles = Vec::new();
        for entry in std::fs::read_dir(read)? {
            let path = entry?.path();
            if path.extension() == Some(OsStr::new("bundle")) {
                bundles.push(path);
            }
        }
        Ok(bundles)
    })
    .await
    .map_err(|err| Error::Git(format!("listing bundles: {err}")))?
    .map_err(|err| Error::Git(format!("listing {}: {err}", dir.display())))?;
    bundles.sort();
    for old in &bundles[..bundles.len().saturating_sub(config.keep)] {
        // Best effort: the next bundle tries again.
        let _ = tokio::fs::remove_file(old).await;
    }
    Ok(path)
}

/// The ref on `origin` holding `run_id`'s latest checkpoint, for the host that takes the run
/// over; the hub offers a taken-over run with it.
pub fn run_ref(run_id: &RunId) -> String {
    format!("refs/herder/runs/{run_id}")
}

/// Commits the worktree at `worktree` as `run_id`'s checkpoint and force-pushes it to
/// `origin` as [`run_ref`], within `timeout`, unless `pushed`, the work the run's last push
/// sent, says it went already. Whether `origin` has it now; `false` when the repository has no
/// `origin`.
///
/// Pushes of one run take turns on `pushed`: they share an index, and one that read the
/// worktree earlier must not replace a later one's work.
pub async fn push_run(
    worktree: &Path,
    run_id: &RunId,
    pushed: &Mutex<Option<String>>,
    timeout: Duration,
) -> Result<bool, Error> {
    let mut pushed = pushed.lock().await;
    if git(worktree, ["remote", "get-url", "origin"])
        .await
        .is_err()
    {
        return Ok(false);
    }
    let index = git(
        worktree,
        [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            &format!("herder-run-{run_id}.index"),
        ],
    )
    .await?;
    let tree = write_tree(worktree, Path::new(&index)).await;
    // Best effort: a leftover index is overwritten next time.
    let _ = tokio::fs::remove_file(&index).await;
    let tree = tree?;
    let head = head(worktree).await;
    let work = format!("{} {tree}", head.as_deref().unwrap_or("-"));
    if pushed.as_ref() == Some(&work) {
        return Ok(true);
    }
    let commit = commit(
        worktree,
        tree,
        head,
        format!("herder run checkpoint\n\nRun: {run_id}"),
    )
    .await?;
    let refspec = format!("{commit}:{}", run_ref(run_id));
    let env = [("GIT_TERMINAL_PROMPT", OsStr::new("0"))];
    let push = run(
        worktree,
        [
            "push",
            "--no-verify",
            "--force",
            "--quiet",
            "origin",
            &refspec,
        ],
        &env,
    );
    tokio::time::timeout(timeout, push)
        .await
        .map_err(|_| Error::Git(format!("pushing to origin took over {timeout:?}")))??;
    *pushed = Some(work);
    Ok(true)
}

/// Fetches `run_id`'s checkpoint, as another host pushed it, from `repo`'s `origin` within
/// `timeout`; returns its ref, or `None` when the repository has no `origin`.
pub async fn fetch_run(
    repo: &Path,
    run_id: &RunId,
    timeout: Duration,
) -> Result<Option<String>, Error> {
    if git(repo, ["remote", "get-url", "origin"]).await.is_err() {
        return Ok(None);
    }
    let name = run_ref(run_id);
    let refspec = format!("+{name}:{name}");
    let env = [("GIT_TERMINAL_PROMPT", OsStr::new("0"))];
    let fetch = run(
        repo,
        ["fetch", "--quiet", "--no-tags", "origin", &refspec],
        &env,
    );
    tokio::time::timeout(timeout, fetch)
        .await
        .map_err(|_| Error::Git(format!("fetching from origin took over {timeout:?}")))??;
    Ok(Some(name))
}

/// The ref of the checkpoint `parent` took for its child `child` on another machine.
pub fn spawn_ref(parent: &SessionId, child: &SessionId) -> String {
    format!("refs/herder/{parent}/spawn-{child}")
}

/// Commits the worktree at `worktree` as the checkpoint `parent` takes for its child `child`
/// on another machine ([`spawn_ref`]), and pushes it to `origin`, waiting for the push;
/// returns its commit. A repository with no `origin`, or a failed push, is an error: a bundle
/// cannot reach another host. Spawn checkpoints are neither turns' checkpoints nor pruned with
/// them.
pub async fn push_spawn(
    config: &Config,
    worktree: &Path,
    parent: &SessionId,
    child: &SessionId,
) -> Result<String, Error> {
    if git(worktree, ["remote", "get-url", "origin"])
        .await
        .is_err()
    {
        return Err(Error::Git(
            "the repository has no `origin` to push your work to".into(),
        ));
    }
    let dir = config.dir.join(parent.as_str());
    create_private_dir(&dir).await?;
    let index = dir.join(format!("index-spawn-{child}"));
    let tree = write_tree(worktree, &index).await;
    // Best effort: a leftover index is overwritten next time.
    let _ = tokio::fs::remove_file(&index).await;
    let commit = commit(
        worktree,
        tree?,
        head(worktree).await,
        format!("herder checkpoint\n\nSession: {parent}\nChild: {child}"),
    )
    .await?;
    let name = spawn_ref(parent, child);
    git(worktree, ["update-ref", &name, &commit]).await?;
    let refspec = format!("{name}:{name}");
    let env = [("GIT_TERMINAL_PROMPT", OsStr::new("0"))];
    let push = run(
        worktree,
        ["push", "--no-verify", "--quiet", "origin", &refspec],
        &env,
    );
    match tokio::time::timeout(config.push_timeout, push).await {
        Ok(Ok(_)) => Ok(commit),
        Ok(Err(err)) => Err(err),
        Err(_) => Err(Error::Git(format!(
            "pushing to origin took over {:?}",
            config.push_timeout
        ))),
    }
}

/// Fetches the checkpoint `parent` pushed for its child `child` ([`push_spawn`]) from
/// `repo`'s `origin` within `timeout`, and checks that it is `commit`.
pub async fn fetch_spawn(
    repo: &Path,
    parent: &SessionId,
    child: &SessionId,
    commit: &str,
    timeout: Duration,
) -> Result<(), Error> {
    let name = spawn_ref(parent, child);
    let refspec = format!("+{name}:{name}");
    let env = [("GIT_TERMINAL_PROMPT", OsStr::new("0"))];
    let fetch = run(
        repo,
        ["fetch", "--quiet", "--no-tags", "origin", &refspec],
        &env,
    );
    tokio::time::timeout(timeout, fetch)
        .await
        .map_err(|_| Error::Git(format!("fetching from origin took over {timeout:?}")))??;
    let fetched = git(repo, ["rev-parse", "--verify", "--quiet", &name]).await?;
    if fetched != commit {
        return Err(Error::Git(format!(
            "origin has {name} at {fetched}, not at {commit}"
        )));
    }
    Ok(())
}

/// The worktree's `HEAD` commit; `None` before its first.
async fn head(worktree: &Path) -> Option<String> {
    git(
        worktree,
        ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .await
    .ok()
}

/// Commits `tree` on `parent` with `message`, as herder; returns the commit.
async fn commit(
    worktree: &Path,
    tree: String,
    parent: Option<String>,
    message: String,
) -> Result<String, Error> {
    let mut args = vec!["commit-tree".to_owned(), "--no-gpg-sign".to_owned(), tree];
    if let Some(parent) = parent {
        args.extend(["-p".to_owned(), parent]);
    }
    args.extend(["-m".to_owned(), message]);
    run(
        worktree,
        &args,
        &[
            ("GIT_AUTHOR_NAME", OsStr::new("herder")),
            ("GIT_AUTHOR_EMAIL", OsStr::new("herder@localhost")),
            ("GIT_COMMITTER_NAME", OsStr::new("herder")),
            ("GIT_COMMITTER_EMAIL", OsStr::new("herder@localhost")),
        ],
    )
    .await
}

/// Stages the worktree in a fresh index at `index`, seeded from the worktree's own so
/// unchanged files are not hashed again, and writes its tree.
async fn write_tree(worktree: &Path, index: &Path) -> Result<String, Error> {
    let own = git(
        worktree,
        ["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )
    .await?;
    match tokio::fs::copy(&own, index).await {
        Ok(_) => {}
        // An empty repository has no index yet.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(Error::Git(format!("copying {own}: {err}"))),
    }
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    run(worktree, ["add", "--all", "--", "."], &env).await?;
    let mut rm = vec![
        "rm".to_owned(),
        "--cached".to_owned(),
        "-r".to_owned(),
        "-f".to_owned(),
        "--quiet".to_owned(),
        "--ignore-unmatch".to_owned(),
        "--".to_owned(),
    ];
    rm.extend(
        DENY.iter()
            .map(|pattern| format!(":(top,glob)**/{pattern}")),
    );
    run(worktree, &rm, &env).await?;
    run(worktree, ["write-tree"], &env).await
}

/// `session_id`'s turn checkpoint refs, oldest first; not the checkpoints it took for its
/// children on other machines.
async fn refs(worktree: &Path, session_id: &SessionId) -> Result<Vec<String>, Error> {
    let listed = git(
        worktree,
        [
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)",
            &format!("refs/herder/{session_id}/"),
        ],
    )
    .await?;
    let spawn = format!("refs/herder/{session_id}/spawn-");
    Ok(listed
        .lines()
        .filter(|name| !name.starts_with(&spawn))
        .map(str::to_owned)
        .collect())
}

async fn create_private_dir(dir: &Path) -> Result<(), Error> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(dir)
        .await
        .map_err(|err| Error::Git(format!("creating {}: {err}", dir.display())))
}

async fn git<I, S>(dir: &Path, args: I) -> Result<String, Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run(dir, args, &[]).await
}

/// Runs git in `dir` with `env` and no hooks, returning its trimmed stdout, or its stderr as
/// the error.
async fn run<I, S>(dir: &Path, args: I, env: &[(&str, &OsStr)]) -> Result<String, Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let hookless = [OsStr::new("-c"), OsStr::new("core.hooksPath=/dev/null")];
    let args: Vec<_> = args.into_iter().collect();
    let mut command = command(
        dir,
        hookless.into_iter().chain(args.iter().map(AsRef::as_ref)),
    );
    command.envs(env.iter().copied());
    let output = command
        .output()
        .await
        .map_err(|err| Error::Git(format!("running git: {err}")))?;
    if !output.status.success() {
        return Err(Error::Git(format!(
            "git failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests;
