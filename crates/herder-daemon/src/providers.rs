//! Provider CLIs on this host: whether each one runs, its `--version`, the newest release its
//! vendor publishes, and the owner-only install or update that runs in a relayed terminal.
//!
//! The probe is the same `--version` [`herder doctor`](../../herder/src/doctor.rs) already
//! runs. Install never runs silently: the owner watches the vendor's documented installer or
//! updater. An installed CLI is updated the way it was installed, as its binary's resolved
//! path tells: a Homebrew formula or cask with `brew upgrade`, a global npm or bun package with
//! that package manager, anything else with the CLI's own updater. herder never reads a
//! provider's config dir.
//!
//! A CLI is probed once per binary: its result is kept until the executable it resolves to
//! changes (path, size or modification time), or herder installs or updates it. A probe that
//! fails is kept the same way and logged once. A version manager's shim (mise, asdf, proto) is
//! never run: its manager is asked which binary it selects, without installing anything, and
//! that binary is probed. A shim of a tool that is not installed is reported as not installed,
//! as running it could start an install.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use herder_adapters::claude::Cli;
use herder_protocol::{ErrorCode, ErrorInfo, HostNeed, Provider, ProviderModel, ProviderStatus};
use portable_pty::CommandBuilder;
use tracing::{debug, warn};

use crate::accounts::{self, Clis};
use crate::fanout::Fanout;

/// How often the daemon re-probes CLIs that may have appeared or been updated outside herder.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// How often the daemon checks GitHub takes the host while it does, and while it does not:
/// it goes over the network, and a hub may never have access.
const GITHUB_INTERVAL: Duration = Duration::from_secs(30 * 60);
const GITHUB_MISSING_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// How often the daemon asks the vendors for their newest releases; first one [`INTERVAL`]
/// after it starts.
pub const LATEST_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// How long a CLI's `--version`, or its own update check, may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the npm packages of Claude Code, Codex and opencode are published.
const NPM_REGISTRY: &str = "https://registry.npmjs.org";

/// The environment that keeps a version manager from installing a tool when one of its shims,
/// or the manager itself, runs: mise's `auto_install`, `exec_auto_install` and
/// `not_found_auto_install` settings. Set on every command herder runs to probe a CLI.
pub const NO_AUTO_INSTALL: [(&str, &str); 3] = [
    ("MISE_AUTO_INSTALL", "false"),
    ("MISE_EXEC_AUTO_INSTALL", "false"),
    ("MISE_NOT_FOUND_AUTO_INSTALL", "false"),
];

/// The command an owner runs in a terminal to install or update a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallRecipe {
    /// The program to run.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
}

/// The CLIs on this host and how to install them. Cheap to clone.
#[derive(Clone)]
pub struct Providers {
    inner: Arc<Inner>,
}

struct Inner {
    binaries: HashMap<Provider, PathBuf>,
    clis: Clis,
    recipes: HashMap<Provider, InstallRecipe>,
    /// The newest release of each provider, as last checked.
    latest: Mutex<HashMap<Provider, String>>,
    /// The models each provider's pickers offer, from the live catalog ([`crate::models`]).
    models: Mutex<HashMap<Provider, Vec<ProviderModel>>>,
    /// Each provider's last probe and the binary it ran, so an unchanged one is not run again.
    probed: Mutex<HashMap<Provider, Probed>>,
    current: Mutex<Vec<ProviderStatus>>,
    /// What the host lacks to get a project's code, as last checked ([`crate::needs`]).
    needs: Mutex<Vec<HostNeed>>,
    fanout: Mutex<Option<Arc<Fanout>>>,
}

/// A provider's last probe.
#[derive(Clone)]
struct Probed {
    seen: Seen,
    /// Its `--version`, if it ran and succeeded.
    version: Option<String>,
}

/// What a provider's program resolved to when it was last probed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seen {
    /// No executable.
    Missing,
    /// A version manager's shim of a tool that is not installed.
    Uninstalled(PathBuf),
    /// This executable, ran.
    Ran(Stamp),
}

/// An executable as it is on disk: a change to any part means it was installed or updated.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    /// Its canonical path, with every symlink followed.
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn of(program: &Path) -> Option<Self> {
        let path = program.canonicalize().ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        Some(Self {
            path,
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

impl Providers {
    /// Probes the five runnable providers using `binaries` or each CLI on `PATH`, as the
    /// [`Cli`] `clis` names for it.
    pub fn new(binaries: HashMap<Provider, PathBuf>, clis: Clis) -> Self {
        let recipes = HashMap::new();
        let inner = Inner {
            binaries,
            clis,
            recipes,
            latest: Mutex::new(HashMap::new()),
            models: Mutex::new(HashMap::new()),
            probed: Mutex::new(HashMap::new()),
            current: Mutex::new(Vec::new()),
            needs: Mutex::new(Vec::new()),
            fanout: Mutex::new(None),
        };
        let providers = Self {
            inner: Arc::new(inner),
        };
        providers.refresh();
        providers
    }

    /// Uses `recipe` for `provider` instead of the documented vendor installer; for tests.
    pub fn with_recipe(self, provider: Provider, recipe: InstallRecipe) -> Self {
        let mut recipes = self.inner.recipes.clone();
        recipes.insert(provider, recipe);
        let latest = lock(&self.inner.latest).clone();
        let models = lock(&self.inner.models).clone();
        let current = lock(&self.inner.current).clone();
        let fanout = lock(&self.inner.fanout).clone();
        let providers = Self {
            inner: Arc::new(Inner {
                binaries: self.inner.binaries.clone(),
                clis: self.inner.clis.clone(),
                recipes,
                latest: Mutex::new(latest),
                models: Mutex::new(models),
                probed: Mutex::new(HashMap::new()),
                current: Mutex::new(current),
                needs: Mutex::new(Vec::new()),
                fanout: Mutex::new(fanout),
            }),
        };
        providers.refresh();
        providers
    }

    /// Reports `version` as `provider`'s newest release, as a check of its vendor would; for
    /// tests and the demo, which reach no vendor.
    pub fn with_latest(self, provider: Provider, version: &str) -> Self {
        lock(&self.inner.latest).insert(provider, version.to_owned());
        self.refresh();
        self
    }

    /// Offers `models` in each provider's pickers, and announces a change.
    pub fn set_models(&self, models: HashMap<Provider, Vec<ProviderModel>>) {
        *lock(&self.inner.models) = models;
        self.refresh();
    }

    /// Announces later probes through `fanout`.
    pub fn publish_to(&self, fanout: Arc<Fanout>) {
        *lock(&self.inner.fanout) = Some(fanout);
        self.publish();
    }

    /// The latest probe.
    pub fn snapshot(&self) -> Vec<ProviderStatus> {
        lock(&self.inner.current).clone()
    }

    /// What the host lacks, as last checked.
    pub fn needs(&self) -> Vec<HostNeed> {
        lock(&self.inner.needs).clone()
    }

    /// Checks what the host lacks, GitHub access too when `github`, else keeping the last
    /// answer about it. Announces a change.
    async fn check_needs(&self, github: bool) {
        let mut needs = crate::needs::check(github).await;
        let git = !needs.contains(&HostNeed::DeveloperTools) && !needs.contains(&HostNeed::Git);
        if !github && git && lock(&self.inner.needs).contains(&HostNeed::Github) {
            needs.push(HostNeed::Github);
        }
        let mut current = lock(&self.inner.needs);
        if *current == needs {
            return;
        }
        *current = needs;
        drop(current);
        self.publish();
    }

    /// Probes each runnable provider whose binary changed since its last probe, and announces
    /// a change.
    pub fn refresh(&self) {
        let latest = lock(&self.inner.latest).clone();
        let models = lock(&self.inner.models).clone();
        let next = accounts::PROVIDERS
            .iter()
            .map(|provider| {
                let cli = self.inner.clis.get(provider).copied().unwrap_or_default();
                let version = self.version(provider);
                ProviderStatus {
                    models: models.get(provider).cloned().unwrap_or_default(),
                    ..status(
                        provider,
                        version,
                        &self.inner.binaries,
                        cli,
                        &self.inner.recipes,
                        latest.get(provider),
                    )
                }
            })
            .collect();
        let mut current = lock(&self.inner.current);
        if *current == next {
            return;
        }
        *current = next;
        drop(current);
        self.publish();
    }

    /// Probes every provider again, even an unchanged one: herder just installed or updated
    /// one, which may have kept its binary's size and modification time.
    pub fn reprobe(&self) {
        lock(&self.inner.probed).clear();
        self.refresh();
    }

    /// `provider`'s `--version`, from its last probe while its binary is unchanged.
    fn version(&self, provider: &Provider) -> Option<String> {
        let program = accounts::program(provider, &self.inner.binaries)?;
        let target = resolve(&program);
        let seen = match &target {
            Target::Missing => Seen::Missing,
            Target::Uninstalled { shim, .. } => Seen::Uninstalled(shim.clone()),
            Target::Binary(binary) => Stamp::of(binary).map_or(Seen::Missing, Seen::Ran),
        };
        if let Some(probed) = lock(&self.inner.probed).get(provider)
            && probed.seen == seen
        {
            return probed.version.clone();
        }
        let version = match (&target, &seen) {
            (Target::Binary(binary), Seen::Ran(_)) => match version_of(binary) {
                Ok(version) => Some(version),
                Err(err) => {
                    warn!(
                        provider = provider.as_str(),
                        "{err}; herder probes it again once {} changes",
                        binary.display()
                    );
                    None
                }
            },
            (Target::Uninstalled { shim, manager }, _) => {
                warn!(
                    provider = provider.as_str(),
                    "{} is a {manager} shim of a tool that is not installed; herder does not run it, \
                     as running it could install the tool",
                    shim.display()
                );
                None
            }
            _ => None,
        };
        let probed = Probed {
            seen,
            version: version.clone(),
        };
        lock(&self.inner.probed).insert(provider.clone(), probed);
        version
    }

    /// Asks the vendors of the installed providers for their newest releases, keeping the last
    /// answer of one that cannot be asked now, and announces a change. Blocks on the network.
    fn check_latest(&self, registry: &str) {
        let installed: Vec<Provider> = self
            .snapshot()
            .into_iter()
            .filter(|status| status.installed)
            .map(|status| status.provider)
            .collect();
        for provider in installed {
            // The binary a shim selects, never the shim, which could install a tool.
            let program = accounts::program(&provider, &self.inner.binaries)
                .map(|program| resolve(&program))
                .and_then(|target| match target {
                    Target::Binary(binary) => Some(binary),
                    Target::Missing | Target::Uninstalled { .. } => None,
                });
            let cli = self.inner.clis.get(&provider).copied().unwrap_or_default();
            match latest_release(&provider, cli, program.as_deref(), registry) {
                Ok(Some(version)) => {
                    lock(&self.inner.latest).insert(provider, version);
                }
                Ok(None) => {}
                Err(err) => debug!(
                    provider = provider.as_str(),
                    "cannot check the newest release: {err}"
                ),
            }
        }
        self.refresh();
    }

    /// The documented installer or updater for `provider`, or why it cannot run.
    pub fn recipe(&self, provider: &Provider) -> Result<InstallRecipe, ErrorInfo> {
        if !accounts::runs(provider) {
            return Err(ErrorInfo {
                code: ErrorCode::BadRequest,
                message: format!("herder cannot run {} sessions", provider.as_str()),
            });
        }
        let status = self
            .snapshot()
            .into_iter()
            .find(|status| status.provider == *provider);
        let installed = status.as_ref().is_some_and(|status| status.installed);
        let cli = self.inner.clis.get(provider).copied().unwrap_or_default();
        recipe(
            provider,
            installed,
            &self.inner.binaries,
            cli,
            &self.inner.recipes,
        )
        .ok_or_else(|| ErrorInfo {
            code: ErrorCode::Unsupported,
            message: format!(
                "herder has no install recipe for {} on this host",
                provider.as_str()
            ),
        })
    }

    /// The command to run in the install terminal.
    pub fn command(&self, provider: &Provider) -> Result<CommandBuilder, ErrorInfo> {
        let recipe = self.recipe(provider)?;
        let mut command = CommandBuilder::new(&recipe.program);
        for arg in &recipe.args {
            command.arg(arg);
        }
        Ok(command)
    }

    /// Probes on `INTERVAL`, and checks the newest releases on `LATEST_INTERVAL`, until
    /// `shutdown`. What the host lacks is checked at once, then on `INTERVAL`: GitHub access
    /// every [`GITHUB_MISSING_INTERVAL`] while the host lacks it, else every
    /// [`GITHUB_INTERVAL`].
    pub async fn run(&self, shutdown: tokio_util::sync::CancellationToken) {
        let start = tokio::time::Instant::now() + INTERVAL;
        let mut latest = tokio::time::interval_at(start, LATEST_INTERVAL);
        let mut github_checked: Option<tokio::time::Instant> = None;
        loop {
            let every = if lock(&self.inner.needs).contains(&HostNeed::Github) {
                GITHUB_MISSING_INTERVAL
            } else {
                GITHUB_INTERVAL
            };
            let github = github_checked.is_none_or(|at| at.elapsed() >= every);
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.check_needs(github) => {
                    // GitHub goes unchecked while git is missing.
                    let needs = lock(&self.inner.needs).clone();
                    let git = !needs.contains(&HostNeed::DeveloperTools)
                        && !needs.contains(&HostNeed::Git);
                    if github && git {
                        github_checked = Some(tokio::time::Instant::now());
                    }
                }
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(INTERVAL) => self.refresh(),
                _ = latest.tick() => {
                    let providers = self.clone();
                    let checked = tokio::task::spawn_blocking(move || {
                        providers.check_latest(NPM_REGISTRY);
                    });
                    if let Err(err) = checked.await {
                        debug!("the newest-release check failed: {err}");
                    }
                }
            }
        }
    }

    fn publish(&self) {
        let Some(fanout) = lock(&self.inner.fanout).clone() else {
            return;
        };
        fanout.providers_changed(&self.snapshot(), &self.needs());
    }
}

/// `provider`'s status from its `--version`, if it ran: whether herder can install or update
/// it, and whether `latest` is newer.
fn status(
    provider: &Provider,
    version: Option<String>,
    binaries: &HashMap<Provider, PathBuf>,
    cli: Cli,
    recipes: &HashMap<Provider, InstallRecipe>,
    latest: Option<&String>,
) -> ProviderStatus {
    let shown = accounts::program(provider, binaries).map(|path| path.display().to_string());
    let installed = version.is_some();
    let latest_version = match (&version, latest) {
        (Some(version), Some(latest)) if newer(latest, version) => Some(latest.clone()),
        _ => None,
    };
    let can_install = recipe(provider, false, binaries, cli, recipes).is_some();
    let can_update = installed && recipe(provider, true, binaries, cli, recipes).is_some();
    ProviderStatus {
        provider: provider.clone(),
        installed,
        version,
        latest_version,
        binary: shown,
        can_install,
        can_update,
        models: Vec::new(),
    }
}

/// What running a provider's program would run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// No such executable, on `PATH` or at its path.
    Missing,
    /// This executable: the program itself, or the binary a version manager's shim selects.
    Binary(PathBuf),
    /// A version manager's shim of a tool that is not installed, which herder must not run:
    /// the manager could install the tool.
    Uninstalled {
        shim: PathBuf,
        /// The version manager, such as `mise`.
        manager: &'static str,
    },
}

/// What running `program`, a path or a name on the daemon's `PATH`, would run, without running
/// it. For a version manager's shim, its manager names the binary it selects; nothing installs.
pub fn resolve(program: &Path) -> Target {
    let found = if program.components().count() > 1 {
        program.to_path_buf()
    } else {
        match program.to_str().and_then(on_path) {
            Some(found) => found,
            None => return Target::Missing,
        }
    };
    let Ok(canonical) = found.canonicalize() else {
        return Target::Missing;
    };
    let Some(manager) = shim_manager(&found, &canonical) else {
        return Target::Binary(found);
    };
    let uninstalled = Target::Uninstalled {
        shim: found.clone(),
        manager,
    };
    let Some(tool) = found.file_name().and_then(|name| name.to_str()) else {
        return uninstalled;
    };
    // The shim itself is the manager when it links to it, as mise's do.
    let manager_binary = if manager_of(&canonical) == Some(manager) {
        Some(canonical.clone())
    } else {
        on_path(manager)
    };
    let Some(manager_binary) = manager_binary else {
        return uninstalled;
    };
    let args = match manager {
        "proto" => ["bin", tool],
        _ => ["which", tool],
    };
    let Ok(text) = output_of(&manager_binary, &args) else {
        return uninstalled;
    };
    let selected = PathBuf::from(text.lines().next().unwrap_or("").trim());
    match selected.canonicalize() {
        Ok(real) if selected.is_absolute() && shim_manager(&selected, &real).is_none() => {
            Target::Binary(selected)
        }
        _ => uninstalled,
    }
}

/// The version manager whose shim `found` is: one in a manager's `shims` directory, or one
/// that resolves to `canonical`, the manager's own binary.
fn shim_manager(found: &Path, canonical: &Path) -> Option<&'static str> {
    manager_of(canonical).or_else(|| shim_dir_manager(found.parent()?))
}

/// The version manager `binary` is, by its name.
fn manager_of(binary: &Path) -> Option<&'static str> {
    match binary.file_name()?.to_str()? {
        "mise" | "rtx" => Some("mise"),
        "asdf" => Some("asdf"),
        "proto" | "proto-shim" => Some("proto"),
        _ => None,
    }
}

/// The version manager whose shims `dir` holds: mise's (or rtx's) `…/mise/shims`, asdf's
/// `~/.asdf/shims` or proto's `~/.proto/shims`.
pub fn shim_dir_manager(dir: &Path) -> Option<&'static str> {
    if dir.file_name()? != "shims" {
        return None;
    }
    match dir.parent()?.file_name()?.to_str()? {
        "mise" | "rtx" | ".mise" => Some("mise"),
        "asdf" | ".asdf" => Some("asdf"),
        "proto" | ".proto" => Some("proto"),
        _ => None,
    }
}

fn version_of(program: &Path) -> std::io::Result<String> {
    let text = output_of(program, &["--version"])?;
    Ok(text.lines().next().unwrap_or("").trim().to_owned())
}

/// What `program` with `args` prints, if it succeeds within [`VERSION_TIMEOUT`].
fn output_of(program: &Path, args: &[&str]) -> std::io::Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .envs(NO_AUTO_INSTALL)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let shown = || format!("`{} {}`", program.display(), args.join(" "));
    let started = std::time::Instant::now();
    loop {
        match child.try_wait()? {
            Some(status) => {
                let output = child.wait_with_output()?;
                if !status.success() {
                    return Err(std::io::Error::other(format!(
                        "{} failed ({status})",
                        shown()
                    )));
                }
                return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            None if started.elapsed() >= VERSION_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::other(format!("{} timed out", shown())));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The newest release of `provider` its vendor publishes: Claude Code, Codex and opencode
/// from their npm packages in `registry`, Grok from its own `grok update --check`. `None` for
/// Cursor, which publishes no version a client can ask for.
fn latest_release(
    provider: &Provider,
    cli: Cli,
    program: Option<&Path>,
    registry: &str,
) -> Result<Option<String>, String> {
    // Only the provider's own CLI is published under its package name.
    if cli != Cli::Claude {
        return Ok(None);
    }
    let package = match provider {
        Provider::Claude => "@anthropic-ai/claude-code",
        Provider::Codex => "@openai/codex",
        Provider::Opencode => "opencode-ai",
        Provider::Grok => {
            let Some(program) = program else {
                return Ok(None);
            };
            let text = output_of(program, &["update", "--check", "--json"])
                .map_err(|err| err.to_string())?;
            let answer: serde_json::Value = serde_json::from_str(text.trim())
                .map_err(|err| format!("grok's update check is not JSON: {err}"))?;
            return Ok(answer["latestVersion"].as_str().map(str::to_owned));
        }
        Provider::Cursor | Provider::Gemini | Provider::Other(_) => return Ok(None),
    };
    let url = format!("{}/{package}/latest", registry.trim_end_matches('/'));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(VERSION_TIMEOUT))
        .build()
        .into();
    let mut body = String::new();
    agent
        .get(&url)
        .call()
        .map_err(|err| format!("cannot reach {url}: {err}"))?
        .body_mut()
        .as_reader()
        .take(1024 * 1024)
        .read_to_string(&mut body)
        .map_err(|err| format!("cannot read {url}: {err}"))?;
    let answer: serde_json::Value =
        serde_json::from_str(&body).map_err(|err| format!("{url} is not JSON: {err}"))?;
    Ok(answer["version"].as_str().map(str::to_owned))
}

/// Whether `latest` is a newer release than `installed`, a CLI's `--version` line such as
/// `2.1.0 (Claude Code)` or `codex-cli 0.46.0`; false when either holds no version.
fn newer(latest: &str, installed: &str) -> bool {
    match (semver_in(latest), semver_in(installed)) {
        (Some(latest), Some(installed)) => latest > installed,
        _ => false,
    }
}

fn semver_in(text: &str) -> Option<semver::Version> {
    text.split_whitespace()
        .find_map(|word| semver::Version::parse(word.trim_start_matches('v')).ok())
}

fn recipe(
    provider: &Provider,
    installed: bool,
    binaries: &HashMap<Provider, PathBuf>,
    cli: Cli,
    recipes: &HashMap<Provider, InstallRecipe>,
) -> Option<InstallRecipe> {
    if let Some(recipe) = recipes.get(provider) {
        return Some(recipe.clone());
    }
    if installed {
        let program = accounts::program(provider, binaries)?;
        return update(provider, &program);
    }
    // Another vendor's CLI installs its own way, which herder does not know.
    if cli != Cli::Claude {
        return None;
    }
    match provider {
        Provider::Claude => Some(shell("curl -fsSL https://claude.ai/install.sh | bash")),
        Provider::Codex => on_path("npm")
            .map(|_| shell("npm install -g @openai/codex@latest"))
            .or_else(|| on_path("brew").map(|_| shell("brew install --cask codex"))),
        Provider::Cursor => Some(shell("curl -fsSL https://cursor.com/install | bash")),
        Provider::Grok => Some(shell("curl -fsSL https://x.ai/cli/install.sh | bash")),
        Provider::Opencode => Some(shell("curl -fsSL https://opencode.ai/install | bash")),
        Provider::Gemini | Provider::Other(_) => None,
    }
}

/// The update of `provider` installed as `program`, the way it was installed.
fn update(provider: &Provider, program: &Path) -> Option<InstallRecipe> {
    let found = if program.components().count() > 1 {
        program.to_path_buf()
    } else {
        on_path(program.to_str()?)?
    };
    let resolved = found.canonicalize().ok()?;
    if let Some(recipe) = homebrew(&resolved).or_else(|| node_global(&resolved)) {
        return Some(recipe);
    }
    let updater = match provider {
        Provider::Claude | Provider::Codex | Provider::Cursor | Provider::Grok => "update",
        Provider::Opencode => "upgrade",
        Provider::Gemini | Provider::Other(_) => return None,
    };
    Some(InstallRecipe {
        program: found,
        args: vec![updater.to_owned()],
    })
}

/// `brew upgrade` of the formula or cask whose keg holds `resolved`, by the `brew` of its own
/// Homebrew prefix: `<prefix>/Cellar/<formula>/…` or `<prefix>/Caskroom/<cask>/…`.
fn homebrew(resolved: &Path) -> Option<InstallRecipe> {
    let parts: Vec<Component> = resolved.components().collect();
    let at = parts
        .iter()
        .position(|part| matches!(part.as_os_str().to_str(), Some("Cellar" | "Caskroom")))?;
    let name = parts.get(at + 1)?.as_os_str().to_str()?;
    let brew: PathBuf = parts[..at].iter().collect::<PathBuf>().join("bin/brew");
    if !brew.is_file() {
        return None;
    }
    let mut args = vec!["upgrade".to_owned()];
    if parts[at].as_os_str() == "Caskroom" {
        args.push("--cask".to_owned());
    }
    args.push(name.to_owned());
    Some(InstallRecipe {
        program: brew,
        args,
    })
}

/// The global reinstall at `@latest` of the npm package that holds `resolved`, by the package
/// manager that installed it: npm's `<prefix>/lib/node_modules/<package>/…`, or bun's
/// `~/.bun/install/global/node_modules/<package>/…`.
fn node_global(resolved: &Path) -> Option<InstallRecipe> {
    let parts: Vec<&str> = resolved
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<_>>()?;
    let at = parts.iter().position(|part| *part == "node_modules")?;
    let package = match parts.get(at + 1)? {
        scope if scope.starts_with('@') => format!("{scope}/{}", parts.get(at + 2)?),
        name => (*name).to_owned(),
    };
    let root = |end: usize| parts[..end].iter().collect::<PathBuf>();
    let (bin, install) = if at >= 3 && parts[at - 3..at] == [".bun", "install", "global"] {
        (root(at - 2).join("bin"), "bun add -g")
    } else if at >= 1 && parts[at - 1] == "lib" {
        (root(at - 1).join("bin"), "npm install -g")
    } else {
        return None;
    };
    let manager = install.split(' ').next()?;
    if !bin.join(manager).is_file() {
        return None;
    }
    // The package manager's own directory comes first on `PATH`: npm runs on the `node`
    // installed beside it, as under nvm.
    Some(InstallRecipe {
        program: PathBuf::from("sh"),
        args: vec![
            "-c".to_owned(),
            format!("PATH=\"$0:$PATH\" exec {install} \"$1\""),
            bin.display().to_string(),
            format!("{package}@latest"),
        ],
    })
}

/// `name` on the daemon's `PATH`: an executable file in one of its absolute directories.
pub(crate) fn on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|program| {
            std::fs::metadata(program)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

fn shell(script: &str) -> InstallRecipe {
    InstallRecipe {
        program: PathBuf::from("sh"),
        args: vec!["-c".to_owned(), script.to_owned()],
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Every update is a single assignment or insert, so a poisoned lock is still consistent.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for Providers {
    fn default() -> Self {
        Self::new(HashMap::new(), Clis::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let staging = tempfile::tempdir().unwrap();
        let source = staging.path().join(name);
        std::fs::write(&source, body).unwrap();
        let mut perms = std::fs::metadata(&source).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&source, perms).unwrap();
        // Copied into place by `cp`: a file this process wrote stays open for writing in every
        // child another test thread forks until it execs, and running it then fails with ETXTBSY.
        let path = dir.join(name);
        let copied = std::process::Command::new("cp")
            .arg(&source)
            .arg(&path)
            .status()
            .unwrap();
        assert!(copied.success());
        path
    }

    #[test]
    fn probe_reads_version_from_a_fake_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let path = script(
            tmp.path(),
            "claude",
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo '2.1.0 (Claude Code)'; exit 0; }\nexit 1\n",
        );
        let binaries = HashMap::from([(Provider::Claude, path.clone())]);
        let statuses = Providers::new(binaries, Clis::new()).snapshot();
        let claude = statuses
            .iter()
            .find(|status| status.provider == Provider::Claude)
            .unwrap();
        assert!(claude.installed);
        assert_eq!(claude.version.as_deref(), Some("2.1.0 (Claude Code)"));
        assert_eq!(claude.binary.as_deref(), Some(path.to_str().unwrap()));
        assert!(claude.can_install);
        assert!(claude.can_update);
    }

    #[test]
    fn each_status_offers_its_providers_catalog_models() {
        let tmp = tempfile::tempdir().unwrap();
        let binaries = HashMap::from([(Provider::Claude, tmp.path().join("no-such-claude"))]);
        let providers = Providers::new(binaries, Clis::new());
        assert!(of(&providers, &Provider::Claude).models.is_empty());
        let opus = ProviderModel {
            id: "opus".into(),
            name: "Claude Opus (latest)".into(),
            detail: None,
        };
        providers.set_models(HashMap::from([(Provider::Claude, vec![opus.clone()])]));
        assert_eq!(of(&providers, &Provider::Claude).models, [opus]);
        assert!(of(&providers, &Provider::Codex).models.is_empty());
    }

    #[test]
    fn a_missing_cli_is_not_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("no-such-claude");
        let binaries = HashMap::from([(Provider::Claude, missing)]);
        let statuses = Providers::new(binaries, Clis::new()).snapshot();
        let claude = statuses
            .iter()
            .find(|status| status.provider == Provider::Claude)
            .unwrap();
        assert!(!claude.installed);
        assert_eq!(claude.version, None);
        assert!(claude.can_install);
        assert!(!claude.can_update);
    }

    #[test]
    fn grok_installs_with_the_xai_installer() {
        let tmp = tempfile::tempdir().unwrap();
        let binaries = HashMap::from([(Provider::Grok, tmp.path().join("no-such-grok"))]);
        let providers = Providers::new(binaries, Clis::new());
        let recipe = providers.recipe(&Provider::Grok).unwrap();
        assert_eq!(
            recipe,
            shell("curl -fsSL https://x.ai/cli/install.sh | bash")
        );
    }

    #[test]
    fn a_compat_cli_gets_no_install_recipe_or_release() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = Clis::from([(Provider::Claude, Cli::Qoder)]);
        let binaries = HashMap::from([(Provider::Claude, tmp.path().join("no-such-qodercli"))]);
        let providers = Providers::new(binaries, clis);
        let error = providers.recipe(&Provider::Claude).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert_eq!(
            latest_release(&Provider::Claude, Cli::Qoder, None, "http://127.0.0.1:9"),
            Ok(None)
        );
    }

    #[test]
    fn gemini_is_not_runnable() {
        let providers = Providers::default();
        let error = providers.recipe(&Provider::Gemini).unwrap_err();
        assert_eq!(error.code, ErrorCode::BadRequest);
    }

    #[test]
    fn a_fake_installer_makes_the_cli_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = tmp.path().join("claude");
        let installer = script(
            tmp.path(),
            "install",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' '#!/bin/sh' '[ \"$1\" = --version ] && {{ echo 9.9.9; exit 0; }}' 'exit 1' > '{}'\nchmod +x '{}'\n",
                cli.display(),
                cli.display()
            ),
        );
        let binaries = HashMap::from([(Provider::Claude, cli.clone())]);
        let providers = Providers::new(binaries, Clis::new()).with_recipe(
            Provider::Claude,
            InstallRecipe {
                program: installer,
                args: Vec::new(),
            },
        );
        assert!(
            !providers
                .snapshot()
                .iter()
                .find(|status| status.provider == Provider::Claude)
                .unwrap()
                .installed
        );

        let recipe = providers.recipe(&Provider::Claude).unwrap();
        let status = Command::new(&recipe.program)
            .args(&recipe.args)
            .status()
            .unwrap();
        assert!(status.success());
        providers.refresh();
        let claude = providers
            .snapshot()
            .into_iter()
            .find(|status| status.provider == Provider::Claude)
            .unwrap();
        assert!(claude.installed);
        assert_eq!(claude.version.as_deref(), Some("9.9.9"));
    }

    /// A CLI at `real`, linked from `link` the way its installer links it onto `PATH`.
    fn linked(real: &Path, link: &Path, body: &str) -> PathBuf {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        let name = real.file_name().unwrap().to_str().unwrap();
        script(real.parent().unwrap(), name, body);
        std::os::unix::fs::symlink(real, link).unwrap();
        link.to_path_buf()
    }

    const VERSION_1: &str = "#!/bin/sh\necho 1.0.0\n";

    #[test]
    fn a_homebrew_formula_or_cask_updates_with_its_own_brew() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().join("homebrew");
        let brew = script(&prefix.join("bin"), "brew", "#!/bin/sh\n");
        let opencode = linked(
            &prefix.join("Cellar/opencode/1.0.0/bin/opencode"),
            &prefix.join("bin/opencode"),
            VERSION_1,
        );
        let claude = linked(
            &prefix.join("Caskroom/claude-code/1.0.0/claude"),
            &prefix.join("bin/claude"),
            VERSION_1,
        );
        let brew = brew.canonicalize().unwrap();
        assert_eq!(
            update(&Provider::Opencode, &opencode),
            Some(InstallRecipe {
                program: brew.clone(),
                args: vec!["upgrade".into(), "opencode".into()],
            })
        );
        assert_eq!(
            update(&Provider::Claude, &claude),
            Some(InstallRecipe {
                program: brew,
                args: vec!["upgrade".into(), "--cask".into(), "claude-code".into()],
            })
        );
    }

    #[test]
    fn a_global_npm_or_bun_package_updates_with_its_package_manager() {
        let tmp = tempfile::tempdir().unwrap();
        // npm's directory as the update names it: resolved, as macOS's temp dir is a link.
        let prefix = tmp.path().canonicalize().unwrap().join("node");
        script(&prefix.join("bin"), "npm", "#!/bin/sh\n");
        let codex = linked(
            &prefix.join("lib/node_modules/@openai/codex/bin/codex.js"),
            &prefix.join("bin/codex"),
            VERSION_1,
        );
        assert_eq!(
            update(&Provider::Codex, &codex),
            Some(InstallRecipe {
                program: PathBuf::from("sh"),
                args: vec![
                    "-c".into(),
                    "PATH=\"$0:$PATH\" exec npm install -g \"$1\"".into(),
                    prefix.join("bin").display().to_string(),
                    "@openai/codex@latest".into(),
                ],
            })
        );

        let bun = prefix.join(".bun");
        script(&bun.join("bin"), "bun", "#!/bin/sh\n");
        let opencode = linked(
            &bun.join("install/global/node_modules/opencode-ai/bin/opencode"),
            &bun.join("bin/opencode"),
            VERSION_1,
        );
        let recipe = update(&Provider::Opencode, &opencode).unwrap();
        assert_eq!(recipe.args[1], "PATH=\"$0:$PATH\" exec bun add -g \"$1\"");
        assert_eq!(recipe.args[2], bun.join("bin").display().to_string());
        assert_eq!(recipe.args[3], "opencode-ai@latest");
    }

    #[test]
    fn a_native_install_updates_with_the_clis_own_updater() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        for (provider, real, link, updater) in [
            (
                Provider::Claude,
                ".local/share/claude/versions/1.0.0",
                ".local/bin/claude",
                "update",
            ),
            (
                Provider::Cursor,
                ".local/share/cursor-agent/versions/1/cursor-agent",
                ".local/bin/cursor-agent",
                "update",
            ),
            (
                Provider::Codex,
                ".codex/releases/1/bin/codex",
                ".local/bin/codex",
                "update",
            ),
            (
                Provider::Grok,
                ".grok/downloads/grok-1",
                ".grok/bin/grok",
                "update",
            ),
            (
                Provider::Opencode,
                ".opencode/bin/opencode",
                ".local/bin/opencode",
                "upgrade",
            ),
        ] {
            let program = linked(&home.join(real), &home.join(link), VERSION_1);
            assert_eq!(
                update(&provider, &program),
                Some(InstallRecipe {
                    program: program.clone(),
                    args: vec![updater.into()],
                }),
                "{provider:?}"
            );
        }
        // An npm package without npm beside it is the CLI's to update.
        let codex = linked(
            &home.join("volta/lib/node_modules/@openai/codex/bin/codex.js"),
            &home.join("volta/bin/codex"),
            VERSION_1,
        );
        assert_eq!(update(&Provider::Codex, &codex).unwrap().args, ["update"]);
    }

    #[test]
    fn the_update_recipe_runs_the_clis_updater() {
        let tmp = tempfile::tempdir().unwrap();
        let cli = tmp.path().join("opencode");
        let body = format!(
            "#!/bin/sh\ncase \"$1\" in\n--version) echo 1.0.0 ;;\nupgrade) printf '#!/bin/sh\\necho 1.1.0\\n' > '{}' ;;\n*) exit 1 ;;\nesac\n",
            cli.display()
        );
        script(tmp.path(), "opencode", &body);
        let providers = Providers::new(HashMap::from([(Provider::Opencode, cli)]), Clis::new());
        let recipe = providers.recipe(&Provider::Opencode).unwrap();
        assert_eq!(recipe.args, ["upgrade"]);
        let status = Command::new(&recipe.program)
            .args(&recipe.args)
            .status()
            .unwrap();
        assert!(status.success());
        providers.refresh();
        let opencode = providers
            .snapshot()
            .into_iter()
            .find(|status| status.provider == Provider::Opencode)
            .unwrap();
        assert_eq!(opencode.version.as_deref(), Some("1.1.0"));
    }

    #[test]
    fn newer_compares_the_versions_in_version_lines() {
        assert!(newer("2.1.4", "2.1.0 (Claude Code)"));
        assert!(newer("0.47.0", "codex-cli 0.46.0"));
        assert!(newer("1.0.63", "grok 1.0.62 (1474f9cbdd91)"));
        assert!(!newer("2.1.0", "2.1.0 (Claude Code)"));
        assert!(!newer("2.0.9", "v2.1.0"));
        assert!(!newer("2026.10.01", "2026.10.01-e373342"));
        assert!(!newer("garbage", "1.0.0"));
    }

    /// A registry on localhost that answers every request with `body`, once per request.
    fn registry(body: &'static str) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 4096];
                let _ = std::io::Read::read(&mut stream, &mut request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        format!("http://{address}")
    }

    #[test]
    fn the_newest_release_comes_from_npm_or_grok() {
        let registry = registry(r#"{"name":"@openai/codex","version":"0.47.0"}"#);
        assert_eq!(
            latest_release(&Provider::Codex, Cli::Claude, None, &registry),
            Ok(Some("0.47.0".into()))
        );
        assert_eq!(
            latest_release(&Provider::Cursor, Cli::Claude, None, &registry),
            Ok(None)
        );

        let tmp = tempfile::tempdir().unwrap();
        let grok = script(
            tmp.path(),
            "grok",
            "#!/bin/sh\n[ \"$*\" = 'update --check --json' ] || exit 1\necho '{\"currentVersion\":\"1.0.62\",\"latestVersion\":\"1.0.63\",\"updateAvailable\":true}'\n",
        );
        assert_eq!(
            latest_release(
                &Provider::Grok,
                Cli::Claude,
                Some(&grok),
                "http://127.0.0.1:9"
            ),
            Ok(Some("1.0.63".into()))
        );
    }

    #[test]
    fn a_newer_release_is_reported_until_installed() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = script(
            tmp.path(),
            "claude",
            "#!/bin/sh\necho '2.1.0 (Claude Code)'\n",
        );
        let providers = Providers::new(HashMap::from([(Provider::Claude, claude)]), Clis::new());
        let claude = |providers: &Providers| {
            providers
                .snapshot()
                .into_iter()
                .find(|status| status.provider == Provider::Claude)
                .unwrap()
        };
        assert_eq!(claude(&providers).latest_version, None);

        providers.check_latest(&registry(r#"{"version":"2.1.4"}"#));
        assert_eq!(claude(&providers).latest_version.as_deref(), Some("2.1.4"));

        // An unreachable registry keeps the last answer.
        providers.check_latest("http://127.0.0.1:9");
        assert_eq!(claude(&providers).latest_version.as_deref(), Some("2.1.4"));

        providers.check_latest(&registry(r#"{"version":"2.1.0"}"#));
        assert_eq!(claude(&providers).latest_version, None);
    }

    /// The status of `provider` after `providers`' last refresh.
    fn of(providers: &Providers, provider: &Provider) -> ProviderStatus {
        providers
            .snapshot()
            .into_iter()
            .find(|status| status.provider == *provider)
            .unwrap()
    }

    /// How many lines `script` appended to `log`, one per run.
    fn runs(log: &Path) -> usize {
        std::fs::read_to_string(log).map_or(0, |text| text.lines().count())
    }

    #[test]
    fn an_unchanged_cli_is_probed_once() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("runs");
        let body = |version: &str| {
            format!(
                "#!/bin/sh\necho run >> '{}'\necho '{version}'\n",
                log.display()
            )
        };
        let bin = tmp.path().join("bin");
        let claude = script(&bin, "claude", &body("2.1.0"));
        let providers = Providers::new(
            HashMap::from([(Provider::Claude, claude.clone())]),
            Clis::new(),
        );
        providers.refresh();
        providers.refresh();
        assert_eq!(runs(&log), 1);
        assert_eq!(
            of(&providers, &Provider::Claude).version.as_deref(),
            Some("2.1.0")
        );

        // An update outside herder changes the binary, which is probed again.
        std::fs::remove_file(&claude).unwrap();
        script(&bin, "claude", &body("2.1.10"));
        providers.refresh();
        providers.refresh();
        assert_eq!(runs(&log), 2);
        assert_eq!(
            of(&providers, &Provider::Claude).version.as_deref(),
            Some("2.1.10")
        );

        // An install or update herder ran probes again even an unchanged binary.
        providers.reprobe();
        assert_eq!(runs(&log), 3);
    }

    #[test]
    fn a_failing_cli_is_not_probed_every_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("runs");
        let claude = script(
            tmp.path(),
            "claude",
            &format!("#!/bin/sh\necho run >> '{}'\nexit 3\n", log.display()),
        );
        let providers = Providers::new(HashMap::from([(Provider::Claude, claude)]), Clis::new());
        for _ in 0..3 {
            providers.refresh();
        }
        assert_eq!(runs(&log), 1);
        assert!(!of(&providers, &Provider::Claude).installed);
    }

    /// A fake mise in `root`, with its shim dir `root/mise/shims`: `mise which <tool>` names
    /// `root/installs/<tool>` when that exists, and any other run, as a shim would, writes
    /// `root/installing`, as a lazy tool's install would start.
    fn fake_mise(root: &Path) -> PathBuf {
        let body = format!(
            "#!/bin/sh\nif [ \"$1\" = which ] && [ -x '{root}/installs/'\"$2\" ]; then echo '{root}/installs/'\"$2\"; exit 0; fi\n[ \"$1\" = which ] && exit 1\necho \"$0 $*\" >> '{root}/installing'\nexit 1\n",
            root = root.display()
        );
        let mise = script(&root.join("bin"), "mise", &body);
        std::fs::create_dir_all(root.join("mise/shims")).unwrap();
        mise
    }

    #[test]
    fn a_mise_shim_of_an_uninstalled_tool_is_never_run() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mise = fake_mise(root);
        let shim = root.join("mise/shims/opencode");
        std::os::unix::fs::symlink(&mise, &shim).unwrap();
        let providers = Providers::new(
            HashMap::from([(Provider::Opencode, shim.clone())]),
            Clis::new(),
        );
        providers.refresh();
        assert!(!root.join("installing").exists());
        let opencode = of(&providers, &Provider::Opencode);
        assert!(!opencode.installed);
        assert_eq!(opencode.binary.as_deref(), Some(shim.to_str().unwrap()));
        assert!(matches!(
            resolve(&shim),
            Target::Uninstalled {
                manager: "mise",
                ..
            }
        ));

        // Once installed, the binary mise selects is probed, not the shim.
        let real = script(&root.join("installs"), "opencode", VERSION_1);
        assert_eq!(resolve(&shim), Target::Binary(real));
        providers.refresh();
        assert_eq!(
            of(&providers, &Provider::Opencode).version.as_deref(),
            Some("1.0.0")
        );
        assert!(!root.join("installing").exists());
    }

    #[test]
    fn shim_dirs_are_recognised() {
        for (dir, manager) in [
            ("/home/a/.local/share/mise/shims", Some("mise")),
            ("/home/a/.local/share/rtx/shims", Some("mise")),
            ("/home/a/.asdf/shims", Some("asdf")),
            ("/home/a/.proto/shims", Some("proto")),
            ("/home/a/.local/bin", None),
            ("/home/a/shims", None),
        ] {
            assert_eq!(shim_dir_manager(Path::new(dir)), manager, "{dir}");
        }
    }
}
