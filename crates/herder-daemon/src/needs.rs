//! What this host lacks to get a project's code ([`HostNeed`]), checked without changing
//! anything: git, which on macOS comes with Apple's developer tools, and access to GitHub. A
//! fresh Mac has neither: `git` there is a stub that asks to install the tools, and the host
//! has no SSH key GitHub knows. The daemon lists them with its providers, rechecked every
//! minute, so an owner sees them on the machine's page before a clone fails on them; the
//! clone itself says which one it failed on ([`crate::projects::clone`]).
//!
//! herder never sets up a key or a login itself: GitHub access is the host's SSH key, or `gh`
//! signed in there, as the owner set them up.

use std::time::Duration;

use herder_protocol::{ErrorCode, ErrorInfo, HostNeed};
use tokio::process::Command;

/// How long one check may take: GitHub over SSH is a network round trip.
const TIMEOUT: Duration = Duration::from_secs(10);

/// What the host lacks now. GitHub is checked only when `github`, as it goes over the network,
/// and is left out while git is missing: nothing could clone either way.
pub(crate) async fn check(github: bool) -> Vec<HostNeed> {
    if let Err(why) = developer_tools().await {
        tracing::debug!("no git: {why}");
        return vec![if cfg!(target_os = "macos") {
            HostNeed::DeveloperTools
        } else {
            HostNeed::Git
        }];
    }
    if github && !(github_ssh().await || gh_signed_in().await) {
        return vec![HostNeed::Github];
    }
    Vec::new()
}

/// `Ok` when git runs here, else the host's words for why not. On macOS, `xcode-select -p`
/// fails while Apple's developer tools are missing; running `git` then would ask to install
/// them, so it is not run. Elsewhere, `git --version`.
pub(crate) async fn developer_tools() -> Result<(), String> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("xcode-select");
        command.arg("-p");
        command
    } else {
        let mut command = Command::new("git");
        command.arg("--version");
        command
    };
    match run(&mut command).await {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(words(&output)),
        Err(err) if cfg!(target_os = "macos") => Err(format!("running xcode-select: {err}")),
        Err(err) => Err(format!("git is not installed: {err}")),
    }
}

/// Whether GitHub takes this host's SSH key: `ssh -T git@github.com`, which never prompts
/// (`BatchMode`) and greets a key it knows with "successfully authenticated", exiting 1 as
/// it gives no shell.
pub(crate) async fn github_ssh() -> bool {
    let output = run(Command::new("ssh").args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "git@github.com",
    ]))
    .await;
    output.is_ok_and(|output| words(&output).contains("successfully authenticated"))
}

/// Whether `gh` is signed in to GitHub here: `gh auth status`.
async fn gh_signed_in() -> bool {
    run(Command::new("gh").args(["auth", "status", "--hostname", "github.com"]))
        .await
        .is_ok_and(|output| output.status.success())
}

/// Whether `gh` is on this host's `PATH`, so a clone over HTTPS can use its credentials.
pub(crate) fn has_gh() -> bool {
    crate::providers::on_path("gh").is_some()
}

/// Asks macOS to install Apple's developer tools: `xcode-select --install` shows Apple's
/// installer on the host and returns at once, for someone there to finish.
pub(crate) async fn install_developer_tools() -> Result<(), ErrorInfo> {
    if !cfg!(target_os = "macos") {
        return Err(ErrorInfo {
            code: ErrorCode::Unsupported,
            message: "install git with this host's package manager".to_owned(),
        });
    }
    if developer_tools().await.is_ok() {
        return Err(ErrorInfo {
            code: ErrorCode::Conflict,
            message: "the developer tools are installed already".to_owned(),
        });
    }
    match run(Command::new("xcode-select").arg("--install")).await {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(ErrorInfo {
            code: ErrorCode::Internal,
            message: format!("xcode-select --install: {}", words(&output)),
        }),
        Err(err) => Err(ErrorInfo {
            code: ErrorCode::Internal,
            message: format!("running xcode-select: {err}"),
        }),
    }
}

/// Runs `command` with no input, killed after [`TIMEOUT`].
async fn run(command: &mut Command) -> std::io::Result<std::process::Output> {
    command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(TIMEOUT, command.output()).await {
        Ok(output) => output,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("did not finish within {} s", TIMEOUT.as_secs()),
        )),
    }
}

/// What a command said, stderr then stdout, trimmed.
fn words(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    [stderr.trim(), stdout.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}
