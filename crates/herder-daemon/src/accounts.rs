//! Provider accounts on this host: the adapter that runs each provider, and the account list
//! clients see.
//!
//! Accounts come from the daemon config ([`crate::config`]) and live only there: an account is
//! a pointer at a login the provider's own CLI keeps, so there is nothing for herder to store.
//! herder never reads, copies or relays what is in an account's config dir; the adapter only
//! sets the CLI's config dir variable.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use herder_adapters::Adapter;
use herder_adapters::acp::{AcpAdapter, AgentProfile};
use herder_adapters::claude::{self, ClaudeAdapter, Cli};
use herder_adapters::codex::{self, CodexAdapter};
use herder_protocol::{Account, AccountId, Provider, Timestamp};

use crate::session::{
    AccountConfig, Accounts, Adapters, EndpointKey, TitleCli, TitleClis, hub_proxy_account,
    is_hub_login_account, is_hub_proxy_account,
};
use crate::usage::{Known, Probe, Probes};

/// Every provider herder can run sessions on.
pub const PROVIDERS: [Provider; 5] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Cursor,
    Provider::Grok,
    Provider::Opencode,
];

/// Whether herder can run `provider`'s sessions.
pub fn runs(provider: &Provider) -> bool {
    PROVIDERS.contains(provider)
}

/// The [`Cli`] each provider runs, by provider; one absent runs its provider's own CLI.
pub type Clis = HashMap<Provider, Cli>;

/// The [`Cli`] `provider` runs, its provider's own when `clis` names none.
fn cli(clis: &Clis, provider: &Provider) -> Cli {
    clis.get(provider).copied().unwrap_or_default()
}

/// The adapter for every provider herder runs, each running the binary `binaries` names for
/// it, else the provider's own CLI on `PATH`, as the [`Cli`] `clis` names for it; ready for
/// accounts added later.
pub fn adapters(binaries: &HashMap<Provider, PathBuf>, clis: &Clis) -> Adapters {
    let mut adapters = Adapters::new();
    for provider in PROVIDERS {
        let adapter = adapter(
            &provider,
            binaries.get(&provider).cloned(),
            cli(clis, &provider),
        );
        if let Some(adapter) = adapter {
            adapters.register(provider, adapter);
        }
    }
    adapters
}

/// The adapter that runs `provider` on `binary`, as `cli`; `None` when herder cannot run it.
fn adapter(provider: &Provider, binary: Option<PathBuf>, cli: Cli) -> Option<Arc<dyn Adapter>> {
    let acp = |mut profile: AgentProfile| {
        if let Some(binary) = &binary {
            profile.program = binary.to_string_lossy().into_owned();
        }
        Arc::new(AcpAdapter::new(profile)) as Arc<dyn Adapter>
    };
    Some(match provider {
        Provider::Claude => Arc::new(match binary {
            Some(program) => ClaudeAdapter { program, cli },
            None => ClaudeAdapter {
                cli,
                ..Default::default()
            },
        }),
        Provider::Codex => Arc::new(match binary {
            Some(program) => CodexAdapter { program },
            None => CodexAdapter::default(),
        }),
        Provider::Cursor => acp(AgentProfile::cursor()),
        Provider::Grok => acp(AgentProfile::grok()),
        Provider::Opencode => acp(AgentProfile::opencode()),
        Provider::Gemini | Provider::Other(_) => return None,
    })
}

/// The CLI herder runs `provider`'s sessions with: the binary `binaries` names for it, else the
/// provider's own CLI, looked up on `PATH`; `None` when herder cannot run it.
pub fn program(provider: &Provider, binaries: &HashMap<Provider, PathBuf>) -> Option<PathBuf> {
    if !runs(provider) {
        return None;
    }
    if let Some(binary) = binaries.get(provider) {
        return Some(binary.clone());
    }
    Some(match provider {
        Provider::Claude => ClaudeAdapter::default().program,
        Provider::Codex => CodexAdapter::default().program,
        Provider::Cursor => PathBuf::from(AgentProfile::cursor().program),
        Provider::Grok => PathBuf::from(AgentProfile::grok().program),
        Provider::Opencode => PathBuf::from(AgentProfile::opencode().program),
        Provider::Gemini | Provider::Other(_) => return None,
    })
}

/// The usage probe ([`crate::usage`]) for every provider that has one, running the same binary
/// as its adapter; ready for accounts added later. A [`Cli`] that reports no usage gets none.
pub fn probes(binaries: &HashMap<Provider, PathBuf>, clis: &Clis) -> Probes {
    let mut probes = Probes::new();
    for provider in &PROVIDERS {
        if cli(clis, provider) != Cli::Claude {
            continue;
        }
        let binary = binaries.get(provider).cloned();
        let probe: Arc<dyn Probe> = match provider {
            Provider::Claude => Arc::new(match binary {
                Some(program) => ClaudeAdapter {
                    program,
                    cli: Cli::Claude,
                },
                None => ClaudeAdapter::default(),
            }),
            Provider::Codex => Arc::new(match binary {
                Some(program) => CodexAdapter { program },
                None => CodexAdapter::default(),
            }),
            _ => continue,
        };
        probes.insert(provider.clone(), probe);
    }
    probes
}

/// The CLI each provider that can title sessions titles them with ([`crate::session::titles`]),
/// the same binary as its adapter; a [`Cli`] that titles none gets none.
pub fn title_clis(binaries: &HashMap<Provider, PathBuf>, clis: &Clis) -> TitleClis {
    let program = |provider: &Provider, name: &str| {
        binaries
            .get(provider)
            .cloned()
            .unwrap_or_else(|| PathBuf::from(name))
    };
    let mut titles = TitleClis::from([
        (
            Provider::Claude,
            TitleCli::claude(program(&Provider::Claude, "claude")),
        ),
        (
            Provider::Codex,
            TitleCli::codex(program(&Provider::Codex, "codex")),
        ),
    ]);
    if cli(clis, &Provider::Claude) != Cli::Claude {
        titles.remove(&Provider::Claude);
    }
    titles
}

/// Points `account`'s CLI at its endpoint in `env`, the environment it runs with, when it is
/// an endpoint account: its base URL and client key, and none of the inherited credentials
/// that would be sent instead. A login account's `env` is left as it is, and so is that of an
/// account whose key is still a hub secret: see [`crate::session`]'s `ready_to_start`.
pub(crate) fn endpoint_env(account: &AccountConfig, env: &mut BTreeMap<String, String>) {
    let Some(endpoint) = &account.endpoint else {
        return;
    };
    let EndpointKey::Held(key) = &endpoint.key else {
        return;
    };
    let (url, key) = (&endpoint.url, key.expose());
    // The config lets only these providers' accounts have an endpoint.
    let vars = match account.provider {
        Provider::Claude => {
            for var in claude::ENDPOINT_ENV_DROP {
                env.remove(var);
            }
            claude::endpoint_env(url, key)
        }
        Provider::Codex => codex::endpoint_env(url, key),
        _ => return,
    };
    for (var, value) in vars {
        env.insert(var.to_owned(), value);
    }
}

/// `accounts` as clients see them, ordered by id, each with the email and windows `usage`
/// holds for it, none until its provider reports them, and since when it needs logging in
/// again, as `needs_login` says, the hub login it is, as `hub_logins` says, and the hub login
/// that already provides it ([`provided_by_hub`]), with `proxy` where the host reaches its
/// hub's CLIProxyAPI.
pub(crate) fn list(
    accounts: &Accounts,
    usage: &Known,
    needs_login: &BTreeMap<AccountId, Timestamp>,
    hub_logins: &BTreeMap<AccountId, String>,
    proxy: Option<&str>,
) -> Vec<Account> {
    accounts
        .iter()
        .map(|(id, account)| Account {
            provided_by_hub: provided_by_hub(id, account, accounts, usage, hub_logins, proxy),
            config_dir: account
                .config_dir
                .as_ref()
                .map(|dir| dir.to_string_lossy().into_owned()),
            account_id: id.clone(),
            provider: account.provider.clone(),
            label: account.label.clone(),
            email: usage.emails.get(id).cloned(),
            usage: usage.windows.get(id).cloned().unwrap_or_default(),
            fallback: account.fallback,
            needs_login: needs_login.get(id).copied(),
            endpoint: account
                .endpoint
                .as_ref()
                .map(|endpoint| endpoint.url.clone()),
            key_secret: account
                .endpoint
                .as_ref()
                .and_then(|endpoint| match &endpoint.key {
                    EndpointKey::Secret(secret) => Some(secret.clone()),
                    EndpointKey::Held(_) => None,
                }),
            hub_login: hub_logins
                .get(id)
                .filter(|_| !is_hub_proxy_account(id))
                .cloned(),
            hub_proxy: is_hub_proxy_account(id) && hub_logins.contains_key(id),
        })
        .collect()
}

/// The hub's account that already provides account `id`, one of the host's own: for an
/// endpoint account pointed at the hub's own CLIProxyAPI, Hub of its provider, which is that
/// proxy; for a login, the hub login of its provider signed in as its email. An endpoint is the hub's proxy when it has the host and port of `proxy`, where the
/// host reaches it, or runs on the client key the hub minted for the host
/// ([`crate::hub::cliproxyapi::KEY_SECRET`]).
fn provided_by_hub(
    id: &AccountId,
    account: &AccountConfig,
    accounts: &Accounts,
    usage: &Known,
    hub_logins: &BTreeMap<AccountId, String>,
    proxy: Option<&str>,
) -> Option<AccountId> {
    if hub_logins.contains_key(id) {
        return None;
    }
    match &account.endpoint {
        Some(endpoint) => {
            let own_key = matches!(&endpoint.key, EndpointKey::Secret(secret)
                if secret.name == crate::hub::cliproxyapi::KEY_SECRET);
            let same_place = proxy.is_some_and(|proxy| same_server(&endpoint.url, proxy));
            let hub = hub_proxy_account(&account.provider);
            ((own_key || same_place) && hub_logins.contains_key(&hub)).then_some(hub)
        }
        None => {
            let email = usage.emails.get(id)?;
            let mut hub = hub_logins.keys().filter(|hub_id| {
                is_hub_login_account(hub_id)
                    && accounts
                        .get(*hub_id)
                        .is_some_and(|login| login.provider == account.provider)
            });
            hub.find(|hub_id| {
                usage
                    .emails
                    .get(*hub_id)
                    .is_some_and(|hub_email| hub_email.eq_ignore_ascii_case(email))
            })
            .cloned()
        }
    }
}

/// Whether URLs `a` and `b` name the same host and port.
fn same_server(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.host_str().is_some()
                && a.host_str() == b.host_str()
                && a.port_or_known_default() == b.port_or_known_default()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use herder_adapters::StartRequest;
    use herder_protocol::{AccountId, PermissionMode, UsageWindow};

    use super::*;
    use crate::session::AccountConfig;

    fn account(provider: Provider, config_dir: Option<&Path>) -> AccountConfig {
        AccountConfig {
            provider,
            label: "Label".into(),
            config_dir: config_dir.map(Path::to_owned),
            fallback: false,
            endpoint: None,
        }
    }

    /// A stand-in CLI that writes its environment to `$OUT` and exits.
    fn env_dumper(dir: &Path) -> PathBuf {
        let staging = tempfile::tempdir().unwrap();
        let source = staging.path().join("cli");
        std::fs::write(&source, "#!/bin/sh\nenv > \"$OUT\"\n").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Copied into place by `cp`: a file this process wrote stays open for writing in every
        // child another test thread forks until it execs, and running it then fails with ETXTBSY.
        let path = dir.join("cli");
        let copied = std::process::Command::new("cp")
            .arg(&source)
            .arg(&path)
            .status()
            .unwrap();
        assert!(copied.success());
        path
    }

    /// Starts `provider`'s registered adapter for `account` and returns the environment the
    /// CLI saw, launched as a session launches it: the daemon's environment, here `OUT`, `PATH`
    /// and an `ANTHROPIC_API_KEY`, with the account's endpoint variables.
    async fn cli_env(adapters: &Adapters, account: &AccountConfig, dir: &Path) -> Vec<String> {
        let out = dir.join(format!("{}.env", account.provider.as_str()));
        let mut env = BTreeMap::from([
            ("OUT".to_owned(), out.to_str().unwrap().to_owned()),
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ]);
        if account.provider == Provider::Claude {
            env.insert("ANTHROPIC_API_KEY".to_owned(), "inherited".to_owned());
        }
        endpoint_env(account, &mut env);
        let request = StartRequest {
            config_dir: account.config_dir.clone(),
            env,
            cwd: dir.to_owned(),
            model: None,
            permission_mode: PermissionMode::Ask,
            seed: Vec::new(),
            resume: None,
            mcp: None,
            mcp_servers: Vec::new(),
            launcher: Vec::new(),
            skills: None,
        };
        let adapter = adapters.get(&account.provider).unwrap();
        // The stand-in exits at once, so the start fails; only its environment matters.
        assert!(adapter.start(request).await.is_err());
        let mut env: Vec<_> = std::fs::read_to_string(out)
            .unwrap()
            .lines()
            // Set by the shell itself.
            .filter(|line| {
                !["PWD=", "OLDPWD=", "SHLVL=", "_="]
                    .iter()
                    .any(|v| line.starts_with(v))
            })
            .map(str::to_owned)
            .collect();
        env.sort();
        env
    }

    #[tokio::test]
    async fn adapters_run_the_configured_binary_with_only_the_accounts_config_dir() {
        let dir = tempfile::tempdir().unwrap();
        let cli = env_dumper(dir.path());
        let codex_home = dir.path().join("codex-home");
        let claude = account(Provider::Claude, None);
        let codex = account(Provider::Codex, Some(&codex_home));
        let binaries = HashMap::from([
            (Provider::Claude, cli.clone()),
            (Provider::Codex, cli.clone()),
        ]);
        let adapters = adapters(&binaries, &Clis::new());

        let out = |provider: &str| format!("OUT={}/{provider}.env", dir.path().display());
        assert_eq!(
            cli_env(&adapters, &claude, dir.path()).await,
            [
                "ANTHROPIC_API_KEY=inherited".into(),
                out("claude"),
                "PATH=/usr/bin:/bin".into()
            ]
        );
        assert_eq!(
            cli_env(&adapters, &codex, dir.path()).await,
            [
                format!("CODEX_HOME={}", codex_home.display()),
                out("codex"),
                "PATH=/usr/bin:/bin".into()
            ]
        );
    }

    #[tokio::test]
    async fn an_endpoint_account_runs_claude_against_its_endpoint_with_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let cli = env_dumper(dir.path());
        let config_dir = dir.path().join(".claude-fleet");
        let fleet = AccountConfig {
            endpoint: Some(crate::session::Endpoint {
                url: "http://127.0.0.1:8317".into(),
                key: crate::session::EndpointKey::Held(
                    herder_protocol::SecretValue::new("cpa-client-key").unwrap(),
                ),
            }),
            ..account(Provider::Claude, Some(&config_dir))
        };
        let adapters = adapters(&HashMap::from([(Provider::Claude, cli)]), &Clis::new());
        assert_eq!(
            cli_env(&adapters, &fleet, dir.path()).await,
            [
                "ANTHROPIC_AUTH_TOKEN=cpa-client-key".to_owned(),
                "ANTHROPIC_BASE_URL=http://127.0.0.1:8317".to_owned(),
                format!("CLAUDE_CONFIG_DIR={}", config_dir.display()),
                format!("OUT={}/claude.env", dir.path().display()),
                "PATH=/usr/bin:/bin".to_owned(),
            ],
            "the endpoint's key replaces an inherited API key"
        );
    }

    #[tokio::test]
    async fn a_codex_endpoint_account_runs_on_a_provider_at_its_endpoint_with_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("cli");
        // The environment as `env_dumper`'s, and the arguments one per line next to it.
        std::fs::write(
            &cli,
            "#!/bin/sh\nenv > \"$OUT\"\nprintf '%s\\n' \"$@\" > \"$OUT.args\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let codex_home = dir.path().join(".codex-fleet");
        let login = account(Provider::Codex, Some(&codex_home));
        let fleet = AccountConfig {
            endpoint: Some(crate::session::Endpoint {
                url: "http://127.0.0.1:8317".into(),
                key: crate::session::EndpointKey::Held(
                    herder_protocol::SecretValue::new("cpa-client-key").unwrap(),
                ),
            }),
            ..login.clone()
        };
        let adapters = adapters(&HashMap::from([(Provider::Codex, cli)]), &Clis::new());
        let args = || std::fs::read_to_string(dir.path().join("codex.env.args")).unwrap();
        assert_eq!(
            cli_env(&adapters, &fleet, dir.path()).await,
            [
                format!("CODEX_HOME={}", codex_home.display()),
                "HERDER_ENDPOINT_KEY=cpa-client-key".to_owned(),
                "HERDER_ENDPOINT_URL=http://127.0.0.1:8317".to_owned(),
                format!("OUT={}/codex.env", dir.path().display()),
                "PATH=/usr/bin:/bin".to_owned(),
            ]
        );
        let args = args();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "app-server",
                "-c",
                "model_provider=\"herder\"",
                "-c",
                "model_providers.herder.name=\"herder\"",
                "-c",
                "model_providers.herder.base_url=\"http://127.0.0.1:8317/v1\"",
                "-c",
                "model_providers.herder.env_key=\"HERDER_ENDPOINT_KEY\"",
                "-c",
                "model_providers.herder.wire_api=\"responses\"",
            ],
            "the key is not among them"
        );
        // A login account of the same provider runs as before.
        assert_eq!(
            cli_env(&adapters, &login, dir.path()).await,
            [
                format!("CODEX_HOME={}", codex_home.display()),
                format!("OUT={}/codex.env", dir.path().display()),
                "PATH=/usr/bin:/bin".to_owned(),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("codex.env.args")).unwrap(),
            "app-server\n"
        );
    }

    #[test]
    fn adapters_cover_every_provider() {
        let adapters = adapters(&HashMap::new(), &Clis::new());
        for provider in PROVIDERS {
            assert!(adapters.get(&provider).is_some(), "{}", provider.as_str());
        }
        assert!(adapters.get(&Provider::Gemini).is_none());
        assert!(super::adapter(&Provider::Gemini, None, Cli::Claude).is_none());
    }

    #[test]
    fn a_qoder_cli_gets_no_usage_probe_and_no_titles() {
        let clis = Clis::from([(Provider::Claude, Cli::Qoder)]);
        let probes = probes(&HashMap::new(), &clis);
        assert!(!probes.contains_key(&Provider::Claude));
        assert!(probes.contains_key(&Provider::Codex));

        let titles = title_clis(&HashMap::new(), &clis);
        assert!(!titles.contains_key(&Provider::Claude));
        assert!(titles.contains_key(&Provider::Codex));
    }

    #[test]
    fn program_is_the_configured_binary_else_the_providers_own_cli() {
        let binaries = HashMap::from([(Provider::Codex, PathBuf::from("/opt/codex"))]);
        let program = |provider: &Provider| program(provider, &binaries);
        assert_eq!(program(&Provider::Codex), Some(PathBuf::from("/opt/codex")));
        assert_eq!(program(&Provider::Claude), Some(PathBuf::from("claude")));
        assert_eq!(
            program(&Provider::Cursor),
            Some(PathBuf::from(AgentProfile::cursor().program))
        );
        for provider in PROVIDERS {
            assert!(program(&provider).is_some(), "{}", provider.as_str());
        }
        assert_eq!(program(&Provider::Gemini), None);
    }

    #[test]
    fn claude_and_codex_title_with_the_configured_binary_and_a_small_model() {
        let binaries = HashMap::from([(Provider::Codex, PathBuf::from("/opt/codex"))]);
        let clis = title_clis(&binaries, &Clis::new());
        assert_eq!(clis.len(), 2);
        let claude = &clis[&Provider::Claude];
        assert_eq!(claude.program, Path::new("claude"));
        assert_eq!(claude.model, "haiku");
        assert_eq!(claude.config_dir_env, "CLAUDE_CONFIG_DIR");
        assert!(claude.args.starts_with(&["-p".to_owned()]));
        let codex = &clis[&Provider::Codex];
        assert_eq!(codex.program, Path::new("/opt/codex"));
        assert_eq!(codex.config_dir_env, "CODEX_HOME");
        assert!(codex.args.starts_with(&["exec".to_owned()]));
    }

    #[test]
    fn the_accounts_the_hub_provides_already_are_marked_with_its_login() {
        let endpoint = |url: &str, key: EndpointKey| AccountConfig {
            endpoint: Some(crate::session::Endpoint {
                url: url.into(),
                key,
            }),
            ..account(Provider::Claude, None)
        };
        let held = || EndpointKey::Held(herder_protocol::SecretValue::new("k").unwrap());
        let hub_key = || EndpointKey::Secret("CLIPROXYAPI_KEY".parse().unwrap());
        let accounts = Accounts::from([
            (
                AccountId::new("claude-main"),
                account(Provider::Claude, None),
            ),
            (
                AccountId::new("claude-other"),
                account(Provider::Claude, None),
            ),
            (AccountId::new("codex"), account(Provider::Codex, None)),
            (
                AccountId::new("vault"),
                endpoint("http://172.20.40.200:8317", held()),
            ),
            (
                AccountId::new("vault-key"),
                endpoint("https://cpa.example.com", hub_key()),
            ),
            (
                AccountId::new("local-model"),
                endpoint("http://172.20.40.200:11434", held()),
            ),
            (
                AccountId::new("vault-claude-ada"),
                endpoint("http://127.0.0.1:1/claude-ada", hub_key()),
            ),
            (
                AccountId::new("vault-claude-bo"),
                endpoint("http://127.0.0.1:1/claude-bo", hub_key()),
            ),
            (
                AccountId::new("hub-claude"),
                endpoint("http://127.0.0.1:1/_", hub_key()),
            ),
        ]);
        let usage = Known {
            windows: BTreeMap::new(),
            emails: BTreeMap::from([
                (AccountId::new("claude-main"), "Bo@example.com".into()),
                (AccountId::new("claude-other"), "cy@example.com".into()),
                (AccountId::new("codex"), "bo@example.com".into()),
                (AccountId::new("vault-claude-ada"), "ada@example.com".into()),
                (AccountId::new("vault-claude-bo"), "bo@example.com".into()),
            ]),
        };
        let hub_logins = BTreeMap::from([
            (AccountId::new("vault-claude-ada"), "claude-ada.json".into()),
            (AccountId::new("vault-claude-bo"), "claude-bo.json".into()),
            (AccountId::new("hub-claude"), String::new()),
        ]);
        let listed = list(
            &accounts,
            &usage,
            &BTreeMap::new(),
            &hub_logins,
            Some("http://172.20.40.200:8317/"),
        );
        let provided: BTreeMap<&str, Option<&str>> = listed
            .iter()
            .map(|account| {
                (
                    account.account_id.as_str(),
                    account.provided_by_hub.as_ref().map(AccountId::as_str),
                )
            })
            .collect();
        assert_eq!(
            provided,
            BTreeMap::from([
                // A login of a hub login's email, whatever its case.
                ("claude-main", Some("vault-claude-bo")),
                ("claude-other", None),
                // The hub has no Codex login.
                ("codex", None),
                // The hub's proxy, by where the host reaches it or by the key it minted: Hub.
                ("vault", Some("hub-claude")),
                ("vault-key", Some("hub-claude")),
                ("local-model", None),
                ("vault-claude-ada", None),
                ("vault-claude-bo", None),
                ("hub-claude", None),
            ])
        );
        // Hub is the proxy, named by no login.
        let hub = listed
            .iter()
            .find(|account| account.account_id.as_str() == "hub-claude")
            .unwrap();
        assert!(hub.hub_proxy && hub.hub_login.is_none());
        assert!(listed.iter().filter(|account| account.hub_proxy).count() == 1);
    }

    #[test]
    fn list_shows_each_account_with_its_usage_and_whether_it_needs_login() {
        let accounts = Accounts::from([
            (
                AccountId::new("claude-main"),
                account(Provider::Claude, Some(Path::new("/secret/dir"))),
            ),
            (AccountId::new("codex"), account(Provider::Codex, None)),
        ]);
        let window = UsageWindow {
            window: "five_hour".into(),
            used_percent: 9.0,
            resets_at: None,
        };
        let usage = Known {
            windows: BTreeMap::from([(AccountId::new("claude-main"), vec![window.clone()])]),
            emails: BTreeMap::from([(AccountId::new("claude-main"), "dev@example.com".into())]),
        };
        let since: Timestamp = "2026-10-25T09:00:00Z".parse().unwrap();
        let needs_login = BTreeMap::from([(AccountId::new("codex"), since)]);
        assert_eq!(
            list(&accounts, &usage, &needs_login, &BTreeMap::new(), None),
            [
                Account {
                    config_dir: Some("/secret/dir".into()),
                    account_id: AccountId::new("claude-main"),
                    provider: Provider::Claude,
                    label: "Label".into(),
                    email: Some("dev@example.com".into()),
                    usage: vec![window],
                    fallback: false,
                    needs_login: None,
                    endpoint: None,
                    key_secret: None,
                    hub_login: None,
                    hub_proxy: false,
                    provided_by_hub: None,
                },
                Account {
                    config_dir: None,
                    account_id: AccountId::new("codex"),
                    provider: Provider::Codex,
                    label: "Label".into(),
                    email: None,
                    usage: Vec::new(),
                    fallback: false,
                    needs_login: Some(since),
                    endpoint: None,
                    key_secret: None,
                    hub_login: None,
                    hub_proxy: false,
                    provided_by_hub: None,
                }
            ]
        );
    }

    #[test]
    fn probes_cover_claude_and_codex_only() {
        let probes = probes(&HashMap::new(), &Clis::new());
        let mut providers: Vec<_> = probes.keys().map(Provider::as_str).collect();
        providers.sort_unstable();
        assert_eq!(providers, ["claude", "codex"]);
    }
}
