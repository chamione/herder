//! Daemon configuration, loaded from a TOML file.
//!
//! # Listening
//!
//! `listen` is the address the daemon accepts clients on, or a list of them; every address is
//! bound, and the links devices sign in with name each one other devices can reach:
//!
//! ```toml
//! listen = "0.0.0.0:7447"                               # every interface; the default
//! listen = ["127.0.0.1:7447", "100.124.135.114:7447"] # loopback and a Tailscale address only
//! ```
//!
//! A list may not be empty or name an address twice.
//!
//! `tunnel` is where `cloudflared`, on this machine, delivers clients that reach the daemon at
//! a public hostname through a Cloudflare Tunnel (`service: http://127.0.0.1:7448` in its
//! ingress). It must be a loopback address, since only `cloudflared` may connect to it, and
//! no `listen` address. Each client still authenticates as on a direct connection: see
//! `docs/public-access.md`. A hub takes tunneled connections the same way, hosts' as well
//! as clients', and may name any address, since in a cluster its `cloudflared` is another
//! pod: there a network policy must keep everything else from the port
//! (`docs/hub-relay.md`).
//!
//! ```toml
//! listen = "127.0.0.1:7447"  # no direct listener on the network
//! tunnel = "127.0.0.1:7448"
//! ```
//!
//! `public_addresses` is where other devices reach the daemon from outside its networks,
//! which it cannot tell from `listen`: the `host:port` of a port forward on the router, of a
//! TCP proxy or of a VPN, or the URL of a tunnel that unwraps HTTPS, such as a Cloudflare
//! Tunnel's hostname. The daemon names them after its `listen` addresses in its hello,
//! invites and claim links, and every device adds them to the machine's addresses on its
//! next connection (`docs/public-access.md`). An owner sets them from the apps too. In a
//! Kubernetes pod the daemon names only these, not its `listen` addresses: the pod's own
//! addresses are reached from inside the cluster only.
//!
//! ```toml
//! public_addresses = ["home.example.net:7447", "wss://box.example.com"]
//! ```
//!
//! A `host` without a port gets 7447; `https://` is read as `wss://` and `http://` as `ws://`.
//! Loopback addresses, which no other device reaches, and duplicates are refused.
//!
//! # The machine's profile
//!
//! `profile_dir` is the herder profile of the machine's user, which the apps, the TUI and
//! `herder vpn` keep: `$XDG_CONFIG_HOME/herder`, else `~/.config/herder`, by default. The daemon
//! reads the WireGuard configs imported there (`wireguard.json`) and reaches other machines and
//! its hub through them, for its own connections and for the clients on this machine it is the
//! gateway of (`docs/remote-access.md`, The daemon is the brain). It writes nothing there.
//!
//! # Accounts
//!
//! Each `[[accounts]]` entry is one provider login on this machine:
//!
//! ```toml
//! [[accounts]]
//! id = "claude-main"            # unique on this daemon; clients and sessions name it
//! provider = "claude"           # claude, codex, cursor, grok or opencode
//! label = "Main"                # shown to clients; the id when absent
//! config_dir = "~/.claude-main" # the CLI's own default location when absent
//! fallback = false              # true: picked only when no other account of its provider is
//!                               # available; naming it still uses it
//!
//! [[accounts]]
//! id = "fleet"                     # an endpoint account: no login, the CLI runs against
//! provider = "claude"              # an API server, such as a CLIProxyAPI or a local model
//! endpoint = "http://127.0.0.1:8317" # server; its http or https base URL
//! key = "cpa-client-key"           # that server's client key, never a provider login token
//! ```
//!
//! An endpoint account names no `config_dir`: herder runs its CLI in `~/.{provider}-{id}`,
//! which holds no login, only the CLI's own state, so its sessions' transcripts carry over to
//! other accounts like any other. Only Claude and Codex accounts can have an endpoint
//! ([`ENDPOINT_PROVIDERS`]). Claude gets `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`
//! ([`herder_adapters::claude::endpoint_env`]); Codex gets a model provider at
//! `<endpoint>/v1` speaking the Responses API, with the key in a variable
//! ([`herder_adapters::codex::endpoint_env`]).
//! The key stays in this file: clients never see it.
//!
//! ```toml
//! [providers.claude]
//! binary = "/opt/claude/bin/claude" # the CLI to run; looked up on `PATH` by default
//! ```
//!
//! # Failover
//!
//! A session whose turn hits its account's usage limit rotates to the available account of its
//! own provider with the most room left, and retries the turn there on the same model. Every
//! account takes part, a `fallback` one only once no other is available; a failover never
//! changes the provider or the model:
//!
//! ```toml
//! [failover]
//! pin = false # true keeps every session on its account
//! ```
//!
//! # Titles
//!
//! A small model titles each session from its conversation ([`crate::session::titles`]), by
//! running the provider's own CLI once on an account's config dir:
//!
//! ```toml
//! [titles]
//! enabled = true          # false gives sessions only the titles users type
//! provider = "claude"     # claude or codex; the titling account's when absent
//! model = "haiku"         # in that provider's naming; haiku for claude, gpt-6-luna for codex
//! account = "claude-main" # an `[[accounts]]` id; the session's own account when absent
//! ```
//!
//! Without `account`, a session is titled on its own account, or, when `provider` is not the
//! session's, on that provider's available account with the most room left. A session whose
//! provider cannot title gets no generated title.
//!
//! # Follow-ups
//!
//! The daemon can prompt an idle agent on its own when its pull request changes, or when it
//! stops with its work unfinished:
//!
//! ```toml
//! [follow_ups]
//! pr_events = true      # prompt on failed or passed checks, conflicts and requested changes
//! stall_after_secs = 0  # idle seconds before a stalled agent is prompted; 0 never prompts it
//! max_stall_nudges = 2  # most prompts a stalled agent gets before it is left to a user
//! ```
//!
//! # Telemetry
//!
//! The daemon shares diagnostics only when its owner turns them on: traces and errors with
//! Sentry, anonymous measurements with PostHog, as herder's privacy page lists them.
//!
//! ```toml
//! [telemetry]
//! enabled = false  # true shares them; false, the default, sends nothing at all
//! dsn = "https://<key>@o0.ingest.de.sentry.io/0"  # Sentry DSN; this build's own when absent
//! ```
//!
//! # MCP servers
//!
//! Each `[[mcp_servers]]` entry is an MCP server every session's CLI gets next to herder's own,
//! whatever its provider and account; see [`crate::mcp::servers`]:
//!
//! ```toml
//! [[mcp_servers]]
//! name = "github"                  # what the CLI calls it: letters, digits, - and _; never
//!                                  # "herder"
//! command = "github-mcp-server"    # a program the CLI runs, over stdio: a name on `PATH`, an
//! args = ["stdio"]                 # absolute path or one starting with ~/
//! env = { GITHUB_HOST = "github.com" }
//! secrets = ["GITHUB_PERSONAL_ACCESS_TOKEN"] # from the host's hub, each as the variable
//!                                  # of its name, through `herder secret run`
//!
//! [[mcp_servers]]
//! name = "linear"
//! url = "https://mcp.linear.app/mcp" # a server at a URL, over streamable HTTP
//! headers = { Authorization = "Bearer {secret:linear/API_KEY}" } # {secret:NAME} or
//!                                  # {secret:set/NAME} takes the value from the host's hub
//! transport = "sse"                # the older HTTP with server-sent events instead
//! project = "github.com/herder-sh/herder" # only this project's sessions get it; every
//!                                  # session by default
//! enabled = false                  # kept, but no session gets it; true by default
//! ```
//!
//! `env` and `headers` are kept in this file as given, so a secret is better in the hub: a
//! stdio server's in `secrets`, a header's as a `{secret:...}` placeholder. Each start of a
//! session's CLI fetches a header's secrets for that session, so the hub grants and audits
//! them as for `herder secret run`, and only the CLI gets their values; a server whose secrets
//! the hub does not hand out is left out of that run, and the session says so. One secret
//! in a set granted to several hosts so serves all of them. Owners list, add, change, remove
//! and turn servers on and off from a client, as part of the settings; a change reaches each
//! session when its CLI next starts.
//!
//! # Resources
//!
//! The `[resources]` table sets the limits every session's CLI runs under and the budget turns
//! are admitted within; see [`ResourcesConfig`] for its keys and defaults.
//!
//! # Settings from a client
//!
//! An owner changes every daemon-wide key from a client ([`set_settings`]): only the keys whose
//! value changed are written, in place, keeping the rest of the file as written.
//!
//! Accounts added from a client ([`crate::login`]) are appended to this file as new
//! `[[accounts]]` entries, which creates it when it does not exist yet; the rest of the file is
//! kept as written. An account removed from a client ([`remove_account`]) loses its entry the
//! same way, unless a project, a bot or the titles still name it; its config dir stays.
//!
//! `config_dir` is handed to the CLI as its config dir variable (`CLAUDE_CONFIG_DIR`,
//! `CODEX_HOME`, ...); without one the variable is not set and the CLI uses its default. It may
//! start with `~/`, must otherwise be absolute, and need not exist yet: logging in creates it.
//! herder never looks inside. Two accounts of one provider cannot share a config dir, as they
//! would be one login, and a Claude account cannot name `~/.claude`: `CLAUDE_CONFIG_DIR`
//! pointed there is not Claude's default login, so omit `config_dir` for that. An account added
//! from a client naming `~/.claude` is saved without one.
//!
//! # Projects
//!
//! The daemon's repositories are the paths `[[project]]` entries declare and the repos of its
//! sessions; nothing else on the host is a project. A project is identified by its `origin`
//! remote. Each `[[project]]` entry overrides one project; see [`crate::projects`]:
//!
//! ```toml
//! [projects]
//! dir = "~/Projects"       # where clone_project clones to; ~/Projects by default
//! setup_timeout_secs = 600 # how long a setup command may run; 10 minutes by default
//! exclude = ["~/Projects/old"] # repositories left out though a session ran in them
//!
//! [[project]]
//! name = "herder"                  # the last segment of the id when absent
//! remotes = [                      # merged into one project; the first gives its id
//!   "git@github.com:herder-sh/herder.git",
//!   "https://gitlab.com/mirror/herder",
//! ]
//! paths = ["~/src/herder-old"]     # clones of it whatever their remote; without `remotes`,
//!                                  # this declares the project by path
//! default_account = "claude-main"  # an `[[accounts]]` id, Hub's (`hub-<provider>`), or a hub login's (`vault-<pin>`)
//! default_permission_mode = "ask"  # read_only, ask, auto_edit or full_access
//! setup_command = "make bootstrap" # run in each new worktree
//! icon = "design/mark.svg"         # the project's icon, relative to its clone; found in the
//!                                  # repository when absent or missing
//! icon_background = "#ffffff"      # drawn behind the icon, for one that needs it
//! private_artifacts = true         # what sessions publish is never uploaded for a public
//!                                  # link; false by default
//! ```
//!
//! Owners add `[[project]]` entries and change their `name`, `default_permission_mode`,
//! `default_account`, `setup_command`, `icon_background` and `private_artifacts` from a client
//! too ([`add_project`],
//! [`set_project_settings`]), and remove projects ([`remove_project`]): a removed project's
//! clones leave every entry's `paths` and go into `exclude`; the rest of the file is kept as
//! written.
//!
//! An entry needs `remotes` or `paths`. No remote or path may appear in two entries.
//!
//! `setup_command` runs with `sh -c` once in every new session worktree of the project, in the
//! session's resource scope, before the agent's first turn; see [`crate::session`].
//!
//! # Bots
//!
//! Each `[[bots]]` entry is a chat bot this host holds; see [`herder_protocol::Bot`] for its
//! keys. Owners put and remove bots from a client ([`put_bot`], [`remove_bot`]), which
//! replaces or removes the whole entry and keeps the rest of the file as written:
//!
//! ```toml
//! [[bots]]
//! bot_id = "trash-can"          # unique on this host
//! kind = "slack"                # slack or telegram
//! name = "trash-can"
//! token = "slack/BOT_TOKEN"     # machine-level secrets of the host's hub, never the tokens
//! app_token = "slack/APP_TOKEN" # Slack's Socket Mode token; none for Telegram
//!
//! [[bots.allow]]                # each person the bot answers; nobody else
//! external_user_id = "U012AB3CD"
//! display_name = "Ada"
//! dm = true                     # each switch false by default
//! channels = true
//! approve = true
//! notify = false
//! owner = true                  # binds channels and changes the bot's memory from the chat
//! user_id = "01J9OWNER"         # the paired user they are, for agents' herder commands; none by default
//!
//! [bots.defaults]               # each key chosen as for any new session when absent
//! project_id = "github.com/herder-sh/herder" # a chat when absent
//! provider = "claude"
//! account_ids = ["claude-main"] # `[[accounts]]` ids, all of one provider
//! model = "opus"
//! permission_mode = "ask"
//!
//! [[bots.channel_bindings]]
//! channel_id = "C012AB3CD"
//! project_id = "github.com/herder-sh/trip1"
//! ```
//!
//! # Hub
//!
//! `mode = "hub"` (or `herder daemon --hub`) runs the daemon as a hub: it runs no
//! sessions and keeps the journals hosts replicate to it; see [`crate::hub`]. The default,
//! `mode = "host"`, runs sessions. A host links to at most one hub, the one its `[hub]`
//! table names, paired the way a client pairs with a daemon; it replicates every session there
//! and fetches its sessions' secrets from it, each of which it can stop doing:
//!
//! ```toml
//! [hub]
//! address = "hub.example.com:7447"
//! fingerprint = "3f9a..."    # the hub's certificate SHA-256, as `herder pair` prints it
//! pairing_code = "ABCDE-FGHJK" # from `herder pair` on the hub; only read until paired
//! backup = true                # replicate every session there; on by default
//! secrets = true               # fetch the sessions' secrets from there; on by default
//! attachments = true           # back up prompt images and files too; off by default
//! attachments_cap = 1073741824 # most bytes of them the hub keeps; 1 GiB by default
//! relay = true                 # clients reach this host through the hub; on by default
//! ```
//!
//! With `attachments`, the hub keeps this host's images and files up to `attachments_cap` bytes,
//! evicting the oldest first; without it the host sends none.
//!
//! `address` is `host:port`, or the URL of a tunnel to the hub, such as
//! `wss://hub.example.com` for a hub behind a Cloudflare Tunnel: a host that moves
//! between networks, or sits behind NAT, reaches its hub there from anywhere.
//!
//! With `relay`, a client paired with the hub and with this host reaches the host through
//! the hub when it cannot dial it: the host opens a connection to the hub for each such
//! client and serves it as it serves a direct one, so the hub forwards bytes it cannot
//! read and the host decides who gets in (`docs/hub-relay.md`).
//!
//! A hub's own `[hub]` table sets how long it keeps archived sessions:
//!
//! ```toml
//! mode = "hub"
//!
//! [hub]
//! archive_retention_days = 90 # archived sessions of online hosts are dropped after this
//! cliproxyapi = "http://127.0.0.1:8317" # a CLIProxyAPI on the hub's machine; see below
//! cliproxyapi_endpoint = "https://hub.example.com:8317" # where hosts reach that CLIProxyAPI
//! ```
//!
//! With `cliproxyapi`, the hub mints a client key for each host in that CLIProxyAPI and
//! grants it to the host as a secret for its own use ([`crate::hub::cliproxyapi`]); it reads
//! the proxy's management secret from `HERDER_CLIPROXYAPI_MANAGEMENT_KEY`, and needs its
//! secrets key. With `cliproxyapi_endpoint` too, it tells each host holding a key where the
//! proxy is, and the apps and TUI offer the hub's logins when adding an account there.
//! Without it the hub forwards each such host to the proxy itself, over the host's own
//! connection to the hub: the host runs the hub's logins as accounts wherever it reaches
//! its hub, and the proxy need be on no network but the hub's (`docs/hub-relay.md`). A
//! host's endpoint account names that secret instead of holding the key:
//!
//! ```toml
//! [[accounts]]
//! id = "fleet"
//! provider = "claude"
//! endpoint = "https://hub.example.com:8317"
//! key_secret = "CLIPROXYAPI_KEY" # fetched from the host's hub when a session starts
//! ```
//!
//! # Work from the hub
//!
//! A host linked to a hub runs the hub's scheduled jobs, children with `needs` and personal
//! agents when the hub hands it one (`docs/specs/scheduled-jobs.md`), and only while its
//! owner marks it 24/7; the hub never sends that work to another person's host. Here the
//! owner marks it, and caps the permission mode that work runs in.
//!
//! ```toml
//! [hub_work]
//! always_on = false              # whether the machine is on around the clock, so the hub
//!                                # runs its jobs and personal agents on it; false by default
//! max_permission = "full_access" # highest permission mode hub work runs in: read_only, ask,
//!                                # auto_edit or full_access; full_access by default
//! ```
//!
//! # Hub web listener
//!
//! In hub mode the optional web listener serves plain HTTP behind operator-managed HTTPS.
//! Point ingress at `listen` below and probe `GET /healthz`. The public URL is an HTTPS
//! origin, with an optional port and trailing slash.
//!
//! ```toml
//! [hub.web]
//! enabled = true
//! listen = "127.0.0.1:8080"
//! public_url = "https://artifacts.example.com"
//! ```
//!
//! Without `enabled = true`, the web listener stays off. With a `[hub.web]` table the
//! config file manages web artifacts; without one, owners set them from a client, kept as
//! such a table's body in `<data_dir>/web.toml` (`set_web_artifacts`).
//!
//! Published artifacts are kept under the hub's data directory and every version stays
//! forever. `retention_days` drops versions published with it set once they are that old,
//! never an artifact's latest one. `[hub.web.storage]` keeps them in a private bucket of an
//! S3-compatible service instead, such as Cloudflare R2, with its keys in the hub's
//! `HERDER_ARTIFACTS_ACCESS_KEY_ID` and `HERDER_ARTIFACTS_SECRET_ACCESS_KEY` environment
//! variables:
//!
//! ```toml
//! [hub.web]
//! enabled = true
//! listen = "127.0.0.1:8080"
//! public_url = "https://artifacts.example.com"
//! retention_days = 365
//!
//! [hub.web.storage]
//! kind = "s3"
//! bucket = "herder-artifacts"
//! endpoint = "https://<account id>.r2.cloudflarestorage.com"
//! region = "auto"
//! ```
//!
//! `path_style = false` addresses the bucket as a subdomain of `endpoint` instead.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use herder_adapters::claude::Cli;
use herder_protocol::{
    AccountId, BackupSettings, Bot, BotId, BotKind, DaemonSettings, FollowUpSettings, LogSettings,
    McpServerSettings, McpTransport, PermissionMode, ProjectDiscovery, ProjectId, Provider,
    ProviderBinary, ResourceSettings, SecretRef, SecretValue, TelemetrySettings, TitleSettings,
    WebArtifactSettings, WebArtifactStorage, is_valid_mcp_server_name,
};
use serde::Deserialize;

use crate::accounts;
use crate::projects::{ProjectEntry, ProjectsConfig};
use crate::resources::ResourcesConfig;
use crate::session::{
    AccountConfig, Accounts, Endpoint, EndpointKey, FailoverConfig, TitlesConfig,
};

/// Port the daemon listens on unless configured otherwise.
pub const DEFAULT_PORT: u16 = 7447;

/// Resolved daemon configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The config file: the one read, or where one is created when an account is added.
    pub path: PathBuf,
    /// Addresses the daemon listens on, as configured: at least one, none twice.
    pub listen: Vec<SocketAddr>,
    /// The loopback address `cloudflared` delivers tunneled clients to, if any.
    pub tunnel: Option<SocketAddr>,
    /// Where other devices reach the daemon from outside its networks, normalized: `host:port`,
    /// or a tunnel's `wss://` or `ws://` URL.
    pub public_addresses: Vec<String>,
    /// Directory holding everything the daemon persists.
    pub data_dir: PathBuf,
    /// The herder profile of the machine's user, whose imported WireGuard configs the daemon
    /// connects through; `None` where neither `$XDG_CONFIG_HOME` nor `$HOME` names one.
    pub profile_dir: Option<PathBuf>,
    /// Logging settings.
    pub log: LogConfig,
    /// What reading the file rewrote in it, once, from before the vault became the hub
    /// ([`crate::migrate`]): logged when the daemon starts, as logging is not up yet.
    pub migrated: Vec<String>,
    /// The provider accounts sessions may run on.
    pub accounts: Accounts,
    /// The CLI to run per provider, where it is not the provider's own name on `PATH`.
    pub binaries: HashMap<Provider, PathBuf>,
    /// The kind of CLI each provider runs, where it is not the provider's own.
    pub clis: HashMap<Provider, Cli>,
    /// How sessions fail over when their account hits a limit.
    pub failover: FailoverConfig,
    /// How sessions are titled.
    pub titles: TitlesConfig,
    /// When the daemon prompts an idle agent on its own.
    pub follow_ups: FollowUpsConfig,
    /// Whether the daemon shares diagnostics, and where.
    pub telemetry: TelemetryConfig,
    /// Limits for the systemd scopes sessions run in.
    pub resources: ResourcesConfig,
    /// Where projects are discovered, and their overrides.
    pub projects: ProjectsConfig,
    /// Whether this daemon runs sessions or is the hub.
    pub mode: Mode,
    /// The hub a host replicates its sessions to, if any.
    pub hub: Option<HubConfig>,
    /// Whether the host takes work from its hub, and in what permission mode.
    pub hub_work: HubWorkConfig,
    /// What a hub keeps, and for how long; read in hub mode only.
    pub retention: Retention,
    pub(crate) hub_web: Option<HubWebConfig>,
    /// The values of the `[hub.web]` table, when the file has one: deployment config then
    /// manages web artifacts, and owners cannot change them from a client.
    pub(crate) hub_web_settings: Option<WebArtifactSettings>,
    /// Base URL of the CLIProxyAPI on a hub's machine whose client keys it keeps for its
    /// hosts; read in hub mode only.
    pub cliproxyapi: Option<String>,
    /// Where hosts reach that CLIProxyAPI, as an endpoint account's URL; read in hub mode
    /// only.
    pub cliproxyapi_endpoint: Option<String>,
    /// The user's MCP servers, in file order, as written.
    pub mcp_servers: Vec<McpServerSettings>,
    /// The chat bots this host holds, in file order, as written.
    pub bots: Vec<Bot>,
    /// What `update_daemon` replaces, when the herder binary runs the daemon as the service
    /// herder installed; never from the file.
    pub self_update: Option<crate::update::SelfUpdate>,
}

/// The projects dir unless the `[projects]` table names another.
pub const DEFAULT_PROJECTS_DIR: &str = "~/Projects";

/// Bytes of images a hub keeps per host unless the host's `[hub]` table says otherwise.
pub const DEFAULT_ATTACHMENTS_CAP: u64 = 1 << 30;

/// What a hub keeps: its `[hub]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// Days an archived session of an online host stays on the hub after its latest event.
    pub archive_days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self { archive_days: 90 }
    }
}

/// What a daemon runs as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Runs sessions for clients.
    #[default]
    Host,
    /// Keeps the journals hosts replicate to it; see [`crate::hub`].
    Hub,
}

/// The `[hub]` table of a host: where it replicates to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubConfig {
    /// The hub's address: `host:port`, or the `wss://` or `ws://` URL of a tunnel to it.
    pub address: String,
    /// SHA-256 of the hub's TLS certificate, lowercase hex.
    pub fingerprint: String,
    /// One-time code from `herder pair` on the hub, for the first connection.
    pub pairing_code: Option<String>,
    /// Whether sessions are replicated to the hub.
    pub backup: bool,
    /// Whether sessions fetch secrets from the hub.
    pub secrets: bool,
    /// Whether prompt images are backed up too.
    pub attachments: bool,
    /// Most bytes of this host's images the hub keeps, when `attachments` is on.
    pub attachments_cap: u64,
    /// Whether clients paired with the hub reach this host through it.
    pub relay: bool,
}

impl HubConfig {
    /// Links to the hub at `address`, pinned to `fingerprint`: backing up and fetching
    /// secrets, images off.
    pub fn new(address: String, fingerprint: String, pairing_code: Option<String>) -> Self {
        Self {
            address,
            fingerprint,
            pairing_code,
            backup: true,
            secrets: true,
            attachments: false,
            attachments_cap: DEFAULT_ATTACHMENTS_CAP,
            relay: true,
        }
    }

    /// The cap the host's hello gives the hub: `None` when images are not backed up.
    pub fn images_cap(&self) -> Option<u64> {
        self.attachments.then_some(self.attachments_cap)
    }
}

/// The resolved listener, canonical public origin and artifact storage for an opted-in hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HubWebConfig {
    pub(crate) listen: SocketAddr,
    pub(crate) public_url: url::Url,
    pub(crate) storage: ArtifactStorage,
    /// Days after publication a version may be dropped, unless it is still its artifact's
    /// latest. `None` keeps every version published meanwhile forever.
    pub(crate) retention_days: Option<u32>,
}

/// Where a hub keeps the bytes of published artifacts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum ArtifactStorage {
    /// Under the hub's data directory.
    #[default]
    Disk,
    /// In a private bucket of an S3-compatible service.
    S3(S3Storage),
}

/// A bucket of an S3-compatible service. Its keys come from the environment, never config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct S3Storage {
    pub(crate) bucket: String,
    /// The service's address, when it is not AWS: R2's account endpoint, say.
    pub(crate) endpoint: Option<url::Url>,
    pub(crate) region: Option<String>,
    /// Addresses the bucket in the path rather than as a subdomain of `endpoint`.
    pub(crate) path_style: bool,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HubWebFile {
    enabled: bool,
    listen: Option<SocketAddr>,
    public_url: Option<String>,
    retention_days: Option<u32>,
    storage: Option<StorageFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StorageKind {
    Disk,
    S3,
}

/// The `[hub.web.storage]` table as written.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageFile {
    kind: StorageKind,
    bucket: Option<String>,
    endpoint: Option<String>,
    region: Option<String>,
    path_style: Option<bool>,
}

impl StorageFile {
    fn resolve(self) -> Result<ArtifactStorage> {
        if self.kind == StorageKind::Disk {
            ensure!(
                self.bucket.is_none()
                    && self.endpoint.is_none()
                    && self.region.is_none()
                    && self.path_style.is_none(),
                "hub.web.storage of kind \"disk\" takes no bucket, endpoint, region or path_style"
            );
            return Ok(ArtifactStorage::Disk);
        }
        let bucket = self
            .bucket
            .filter(|bucket| !bucket.trim().is_empty())
            .context("hub.web.storage.bucket is required for kind \"s3\"")?;
        let endpoint = self
            .endpoint
            .map(|raw| {
                let url = url::Url::parse(&raw).context("invalid hub.web.storage.endpoint")?;
                ensure!(
                    matches!(url.scheme(), "https" | "http")
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none(),
                    "hub.web.storage.endpoint must be an http or https URL without credentials"
                );
                Ok(url)
            })
            .transpose()?;
        if let Some(region) = &self.region {
            ensure!(
                !region.trim().is_empty(),
                "hub.web.storage.region must not be empty"
            );
        }
        Ok(ArtifactStorage::S3(S3Storage {
            bucket,
            endpoint,
            region: self.region,
            path_style: self.path_style.unwrap_or(true),
        }))
    }
}

impl HubWebFile {
    /// The values as written, without checking them.
    fn settings(&self) -> WebArtifactSettings {
        let storage = match &self.storage {
            None
            | Some(StorageFile {
                kind: StorageKind::Disk,
                ..
            }) => WebArtifactStorage::Disk,
            Some(storage) => WebArtifactStorage::S3 {
                bucket: storage.bucket.clone().unwrap_or_default(),
                endpoint: storage.endpoint.clone(),
                region: storage.region.clone(),
                path_style: storage.path_style.unwrap_or(true),
            },
        };
        WebArtifactSettings {
            enabled: self.enabled,
            listen: self.listen.map(|listen| listen.to_string()),
            public_url: self.public_url.clone(),
            retention_days: self.retention_days,
            storage,
        }
    }

    fn resolve(self) -> Result<Option<HubWebConfig>> {
        if !self.enabled {
            return Ok(None);
        }
        let listen = self
            .listen
            .context("hub.web.listen is required when enabled")?;
        let raw = self
            .public_url
            .context("hub.web.public_url is required when enabled")?;
        let authority = raw
            .split_once("://")
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
            .map_or("", |(_, authority)| authority);
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        ensure!(
            !authority.is_empty()
                && !authority.ends_with(':')
                && !authority.contains(['/', '\\', '@', '?', '#'])
                && !authority
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control()),
            "hub.web.public_url must be an HTTPS origin without credentials, path, query or fragment"
        );
        let public_url = url::Url::parse(&raw).context("invalid hub.web.public_url")?;
        ensure!(
            self.retention_days != Some(0),
            "hub.web.retention_days must be at least 1"
        );
        let storage = self
            .storage
            .map(StorageFile::resolve)
            .transpose()?
            .unwrap_or_default();
        Ok(Some(HubWebConfig {
            listen,
            public_url,
            storage,
            retention_days: self.retention_days,
        }))
    }
}

/// `settings` as the body of a `[hub.web]` table: its keys, and `[storage]` for an
/// S3-compatible bucket. Owners' settings are kept as this, so they are read exactly as a
/// hub's config file is.
pub(crate) fn hub_web_toml(settings: &WebArtifactSettings) -> String {
    let int = |value: u32| toml_edit::value(i64::from(value));
    let mut doc = toml_edit::DocumentMut::new();
    doc.insert("enabled", toml_edit::value(settings.enabled));
    if let Some(listen) = &settings.listen {
        doc.insert("listen", toml_edit::value(listen.as_str()));
    }
    if let Some(url) = &settings.public_url {
        doc.insert("public_url", toml_edit::value(url.as_str()));
    }
    if let Some(days) = settings.retention_days {
        doc.insert("retention_days", int(days));
    }
    if let WebArtifactStorage::S3 {
        bucket,
        endpoint,
        region,
        path_style,
    } = &settings.storage
    {
        let mut table = toml_edit::Table::new();
        table.insert("kind", toml_edit::value("s3"));
        table.insert("bucket", toml_edit::value(bucket.as_str()));
        if let Some(endpoint) = endpoint {
            table.insert("endpoint", toml_edit::value(endpoint.as_str()));
        }
        if let Some(region) = region {
            table.insert("region", toml_edit::value(region.as_str()));
        }
        table.insert("path_style", toml_edit::value(*path_style));
        doc.insert("storage", toml_edit::Item::Table(table));
    }
    doc.to_string()
}

/// Reads the body of a `[hub.web]` table: its values as written, and the listener, origin
/// and storage they resolve to, when enabled. Every check a hub's config file gets applies.
pub(crate) fn read_hub_web(text: &str) -> Result<(WebArtifactSettings, Option<HubWebConfig>)> {
    let file: HubWebFile = toml::from_str(text)?;
    let settings = file.settings();
    Ok((settings, file.resolve()?))
}

/// The `[hub]` table as written: a host's or a hub's keys.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HubFile {
    address: Option<String>,
    fingerprint: Option<String>,
    pairing_code: Option<String>,
    backup: Option<bool>,
    secrets: Option<bool>,
    attachments: Option<bool>,
    attachments_cap: Option<u64>,
    relay: Option<bool>,
    archive_retention_days: Option<u32>,
    web: Option<HubWebFile>,
    cliproxyapi: Option<String>,
    cliproxyapi_endpoint: Option<String>,
}

/// When the daemon prompts an idle agent on its own: the `[follow_ups]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FollowUpsConfig {
    /// Whether an agent is prompted when its pull request's checks fail or pass, it stops
    /// merging cleanly, or a reviewer requests changes.
    pub pr_events: bool,
    /// Seconds an agent may sit idle with its work unfinished before it is prompted; 0 never
    /// prompts it.
    pub stall_after_secs: u64,
    /// Most times a stalled agent is prompted before it is left to a user.
    pub max_stall_nudges: u32,
}

impl Default for FollowUpsConfig {
    fn default() -> Self {
        let FollowUpSettings {
            pr_events,
            stall_after_secs,
            max_stall_nudges,
        } = FollowUpSettings::default();
        Self {
            pr_events,
            stall_after_secs,
            max_stall_nudges,
        }
    }
}

/// Whether the host takes work from its hub, and in what permission mode: the `[hub_work]`
/// table. It reports both to the hub, which offers work by them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HubWorkConfig {
    /// The highest permission mode the host runs hub work in.
    pub max_permission: PermissionMode,
    /// Whether its owner marked it 24/7: the hub runs scheduled jobs, children with `needs`
    /// and personal agents only on machines marked so.
    pub always_on: bool,
}

impl Default for HubWorkConfig {
    fn default() -> Self {
        Self {
            max_permission: PermissionMode::FullAccess,
            always_on: false,
        }
    }
}

impl From<HubWorkConfig> for herder_protocol::HubWorkSettings {
    fn from(config: HubWorkConfig) -> Self {
        Self {
            max_permission: config.max_permission,
            always_on: config.always_on,
        }
    }
}

impl From<herder_protocol::HubWorkSettings> for HubWorkConfig {
    fn from(settings: herder_protocol::HubWorkSettings) -> Self {
        Self {
            max_permission: settings.max_permission,
            always_on: settings.always_on,
        }
    }
}

/// Whether the daemon shares diagnostics: the `[telemetry]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelemetryConfig {
    /// Whether the daemon shares diagnostics; off by default.
    pub enabled: bool,
    /// Sentry DSN traces and errors go to; this build's own when absent.
    pub dsn: Option<String>,
}

/// Logging settings: the `[log]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    /// A `tracing` env-filter directive, e.g. `info` or `herder_daemon=debug,info`.
    pub level: String,
    /// Output format.
    pub format: LogFormat,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
            format: LogFormat::Pretty,
        }
    }
}

/// Log output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Human-readable lines, coloured when stderr is a terminal.
    Pretty,
    /// One JSON object per line.
    Json,
}

/// The file as written; `data_dir` stays optional because its default depends on the environment.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigFile {
    /// What reading the file rewrote in it; see [`Config::migrated`].
    #[serde(skip)]
    migrated: Vec<String>,
    listen: Listen,
    tunnel: Option<SocketAddr>,
    public_addresses: Vec<String>,
    data_dir: Option<PathBuf>,
    profile_dir: Option<PathBuf>,
    log: LogConfig,
    accounts: Vec<AccountFile>,
    providers: BTreeMap<String, ProviderFile>,
    failover: FailoverConfig,
    titles: TitlesFile,
    follow_ups: FollowUpsConfig,
    telemetry: TelemetryConfig,
    resources: ResourcesConfig,
    projects: ProjectsFile,
    project: Vec<ProjectFile>,
    mode: Mode,
    hub: Option<HubFile>,
    hub_work: HubWorkConfig,
    mcp_servers: Vec<McpServerFile>,
    bots: Vec<Bot>,
}

impl Default for ConfigFile {
    fn default() -> Self {
        Self {
            listen: Listen::One(SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::UNSPECIFIED,
                DEFAULT_PORT,
            ))),
            tunnel: None,
            public_addresses: Vec::new(),
            migrated: Vec::new(),
            data_dir: None,
            profile_dir: None,
            log: LogConfig::default(),
            accounts: Vec::new(),
            providers: BTreeMap::new(),
            failover: FailoverConfig::default(),
            titles: TitlesFile::default(),
            follow_ups: FollowUpsConfig::default(),
            telemetry: TelemetryConfig::default(),
            resources: ResourcesConfig::default(),
            projects: ProjectsFile::default(),
            project: Vec::new(),
            mode: Mode::default(),
            hub: None,
            hub_work: HubWorkConfig::default(),
            mcp_servers: Vec::new(),
            bots: Vec::new(),
        }
    }
}

/// `listen` as written: one address or a list.
#[derive(Debug, Deserialize)]
#[serde(
    untagged,
    expecting = "an address such as \"0.0.0.0:7447\", or a list of them"
)]
enum Listen {
    One(SocketAddr),
    Many(Vec<SocketAddr>),
}

/// `tunnel`, checked: loopback on a host, since only `cloudflared` on this machine may reach
/// it, and no address `listen` binds too. A hub's may be any address: in a cluster its
/// `cloudflared` is another pod, and the cluster's network policy says who reaches the port.
fn resolve_tunnel(
    tunnel: Option<SocketAddr>,
    listen: &[SocketAddr],
    mode: Mode,
) -> Result<Option<SocketAddr>> {
    let Some(tunnel) = tunnel else {
        return Ok(None);
    };
    ensure!(
        mode == Mode::Hub || tunnel.ip().is_loopback(),
        "`tunnel` must be a loopback address such as 127.0.0.1:7448, not {tunnel}: only \
         cloudflared on this machine may connect to it"
    );
    ensure!(
        !listen.contains(&tunnel),
        "`tunnel` and `listen` both name {tunnel}"
    );
    Ok(Some(tunnel))
}

/// `public_addresses`, each normalized ([`remote_address`]): none twice, and none loopback.
pub(crate) fn resolve_public_addresses(addresses: Vec<String>) -> Result<Vec<String>> {
    let mut resolved: Vec<String> = Vec::with_capacity(addresses.len());
    for address in addresses {
        let normalized =
            remote_address(&address).map_err(|why| anyhow::anyhow!("public_addresses: {why}"))?;
        let host = match url::Url::parse(&normalized) {
            Ok(url) if normalized.contains("://") => url.host_str().map(str::to_owned),
            _ => normalized.rsplit_once(':').map(|(host, _)| host.to_owned()),
        }
        .unwrap_or_default();
        let host = host.trim_matches(['[', ']']);
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        ensure!(
            !loopback,
            "public_addresses: {address} is this machine itself, which no other device reaches"
        );
        ensure!(
            !resolved.contains(&normalized),
            "public_addresses: {address} is named twice"
        );
        resolved.push(normalized);
    }
    Ok(resolved)
}

/// The addresses `listen` names: at least one, none twice.
fn resolve_listen(listen: Listen) -> Result<Vec<SocketAddr>> {
    let addresses = match listen {
        Listen::One(address) => vec![address],
        Listen::Many(addresses) => addresses,
    };
    ensure!(!addresses.is_empty(), "`listen` names no address");
    let mut seen = HashSet::new();
    for address in &addresses {
        ensure!(seen.insert(address), "`listen` names {address} twice");
    }
    Ok(addresses)
}

/// The `[titles]` table as written.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TitlesFile {
    enabled: bool,
    provider: Option<String>,
    model: Option<String>,
    account: Option<String>,
}

impl Default for TitlesFile {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: None,
            model: None,
            account: None,
        }
    }
}

/// The `[projects]` table as written.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProjectsFile {
    dir: Option<PathBuf>,
    exclude: Vec<PathBuf>,
    setup_timeout_secs: Option<u64>,
}

/// One `[[project]]` entry as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectFile {
    name: Option<String>,
    #[serde(default)]
    remotes: Vec<String>,
    #[serde(default)]
    paths: Vec<PathBuf>,
    default_account: Option<String>,
    default_permission_mode: Option<PermissionMode>,
    setup_command: Option<String>,
    icon: Option<PathBuf>,
    icon_background: Option<String>,
    #[serde(default)]
    private_artifacts: bool,
}

/// One `[[accounts]]` entry as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountFile {
    id: String,
    provider: String,
    label: Option<String>,
    config_dir: Option<PathBuf>,
    #[serde(default)]
    fallback: bool,
    endpoint: Option<String>,
    key: Option<String>,
    key_secret: Option<String>,
}

/// One `[[mcp_servers]]` entry as written: `command` for a stdio server, `url` for one over
/// HTTP.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpServerFile {
    name: String,
    #[serde(default = "enabled")]
    enabled: bool,
    project: Option<ProjectId>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    secrets: Vec<SecretRef>,
    url: Option<String>,
    transport: Option<McpTransportFile>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

/// An MCP server is on unless its entry says otherwise.
fn enabled() -> bool {
    true
}

/// `transport` of an `[[mcp_servers]]` entry; implied by `command` or `url` when absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum McpTransportFile {
    Stdio,
    Http,
    Sse,
}

/// One `[providers.<name>]` table as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderFile {
    binary: PathBuf,
    /// Another vendor's CLI that speaks this provider's protocol, where it is not the
    /// provider's own.
    compat: Option<Compat>,
}

/// The `compat` value of a `[providers.<name>]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum Compat {
    /// Qoder CLI speaks Claude Code's stream-json protocol.
    #[serde(rename = "qodercli")]
    Qodercli,
}

impl Config {
    /// Loads the configuration from the process environment.
    ///
    /// `explicit` is the path given by `--config` or `HERDER_CONFIG`; it must exist. Without it,
    /// `$XDG_CONFIG_HOME/herder/daemon.toml` is read, and a missing file means defaults.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        Self::load_with_env(explicit, |key| std::env::var_os(key))
    }

    fn load_with_env(
        explicit: Option<&Path>,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self> {
        let (path, file) = match explicit {
            Some(path) => {
                let file = read(path)?
                    .with_context(|| format!("config file {} not found", path.display()))?;
                (path.to_owned(), file)
            }
            None => {
                let path = xdg_dir(&env, "XDG_CONFIG_HOME", ".config")?.join("herder/daemon.toml");
                let file = read(&path)?.unwrap_or_default();
                (path, file)
            }
        };
        resolve(path, file, &env)
    }

    /// Loads the config file at `path`, or the defaults when there is none, as the daemon
    /// would at its next start.
    pub fn load_file(path: &Path) -> Result<Self> {
        let file = read(path)?.unwrap_or_default();
        resolve(path.to_owned(), file, &|key| std::env::var_os(key))
    }

    /// The daemon-wide settings, as clients see them.
    pub fn settings(&self) -> DaemonSettings {
        let path = |path: &PathBuf| path.display().to_string();
        let mut binaries: Vec<_> = self
            .binaries
            .iter()
            .map(|(provider, binary)| ProviderBinary {
                provider: provider.clone(),
                binary: path(binary),
            })
            .collect();
        binaries.sort_by(|a, b| a.provider.as_str().cmp(b.provider.as_str()));
        let resources = &self.resources;
        let hub = self.hub.as_ref();
        DaemonSettings {
            listen: self.listen.iter().map(ToString::to_string).collect(),
            public_addresses: self.public_addresses.clone(),
            log: LogSettings {
                level: self.log.level.clone(),
                format: match self.log.format {
                    LogFormat::Pretty => herder_protocol::LogFormat::Pretty,
                    LogFormat::Json => herder_protocol::LogFormat::Json,
                },
            },
            binaries,
            failover: self.failover.settings(),
            titles: TitleSettings {
                enabled: self.titles.enabled,
                provider: self.titles.provider.clone(),
                model: self.titles.model.clone(),
                account: self.titles.account.clone(),
            },
            follow_ups: FollowUpSettings {
                pr_events: self.follow_ups.pr_events,
                stall_after_secs: self.follow_ups.stall_after_secs,
                max_stall_nudges: self.follow_ups.max_stall_nudges,
            },
            resources: ResourceSettings {
                memory_max_percent: resources.memory_max_percent,
                memory_high_percent: resources.memory_high_percent,
                cpu_weight: resources.cpu_weight,
                child_cpu_weight: resources.child_cpu_weight,
                nice: resources.nice,
                max_turns: resources.max_turns,
                min_memory_available_mib: resources.min_memory_available_mib,
                max_memory_pressure: resources.max_memory_pressure,
                max_load_percent: resources.max_load_percent,
            },
            projects: ProjectDiscovery {
                dir: path(&self.projects.dir),
                exclude: self.projects.exclude.iter().map(path).collect(),
                setup_timeout_secs: self.projects.setup_timeout.as_secs(),
            },
            backup: BackupSettings {
                attachments: hub.is_some_and(|hub| hub.attachments),
                attachments_cap: hub.map_or(DEFAULT_ATTACHMENTS_CAP, |hub| hub.attachments_cap),
                archive_retention_days: self.retention.archive_days,
            },
            mcp_servers: self.mcp_servers.clone(),
            telemetry: TelemetrySettings {
                enabled: self.telemetry.enabled,
                dsn: self.telemetry.dsn.clone(),
            },
        }
    }
}

/// Validates the file as written, read from `path`, and resolves the configuration it says.
fn resolve(
    path: PathBuf,
    file: ConfigFile,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<Config> {
    let data_dir = match file.data_dir {
        Some(dir) => dir,
        None => xdg_dir(env, "XDG_DATA_HOME", ".local/share")?.join("herder"),
    };
    let profile_dir = file.profile_dir.or_else(|| {
        xdg_dir(env, "XDG_CONFIG_HOME", ".config")
            .ok()
            .map(|dir| dir.join("herder"))
    });
    let listen = resolve_listen(file.listen)?;
    let tunnel = resolve_tunnel(file.tunnel, &listen, file.mode)?;
    let public_addresses = resolve_public_addresses(file.public_addresses)?;
    file.resources.validate()?;
    let accounts = resolve_accounts(file.accounts, env)?;
    let projects = resolve_projects(file.projects, file.project, &accounts, env)?;
    let titles = resolve_titles(file.titles, &accounts)?;
    let HubSide {
        hub,
        retention,
        hub_web,
        hub_web_settings,
        cliproxyapi,
        cliproxyapi_endpoint,
    } = resolve_hub(file.mode, file.hub)?;
    let mcp_servers = resolve_mcp_servers(file.mcp_servers, env)?;
    validate_bots(&file.bots, &accounts)?;
    let (binaries, clis) = resolve_providers(file.providers, env)?;
    Ok(Config {
        path,
        listen,
        tunnel,
        public_addresses,
        data_dir,
        profile_dir,
        log: file.log,
        migrated: file.migrated,
        accounts,
        binaries,
        clis,
        failover: file.failover,
        titles,
        follow_ups: file.follow_ups,
        telemetry: file.telemetry,
        resources: file.resources,
        projects,
        mode: file.mode,
        hub,
        hub_work: file.hub_work,
        retention,
        hub_web,
        hub_web_settings,
        cliproxyapi,
        cliproxyapi_endpoint,
        mcp_servers,
        bots: file.bots,
        self_update: None,
    })
}

/// Validates the `[[bots]]` entries against the `[[accounts]]` ones.
fn validate_bots(bots: &[Bot], accounts: &Accounts) -> Result<()> {
    let mut ids = HashSet::new();
    for bot in bots {
        let id = bot.bot_id.as_str();
        ensure!(
            valid_id(id),
            "bot id {id:?} must be ASCII letters, digits, -, _ or ."
        );
        ensure!(ids.insert(id), "two bots entries have the id {id:?}");
        validate_bot(bot, accounts).with_context(|| format!("bot {id:?}"))?;
    }
    Ok(())
}

/// Validates one `[[bots]]` entry.
fn validate_bot(bot: &Bot, accounts: &Accounts) -> Result<()> {
    ensure!(
        !bot.name.trim().is_empty() && !bot.name.contains('\n'),
        "name must be one line, not blank"
    );
    match bot.kind {
        BotKind::Slack => ensure!(
            bot.app_token.is_some(),
            "a Slack bot needs app_token, its Socket Mode token"
        ),
        BotKind::Telegram => ensure!(bot.app_token.is_none(), "a Telegram bot has no app_token"),
        BotKind::Unknown => bail!("kind must be slack or telegram"),
    }
    if let Some(instructions) = &bot.instructions {
        crate::bots::memory::check_instructions(instructions)
            .map_err(|err| anyhow::anyhow!("instructions: {err}"))?;
    }
    let mut people = HashSet::new();
    for user in &bot.allow {
        let id = &user.external_user_id;
        ensure!(!id.trim().is_empty(), "allow names a person without an id");
        ensure!(people.insert(id), "allow names {id:?} twice");
    }
    let mut channels = HashSet::new();
    for binding in &bot.channel_bindings {
        let id = &binding.channel_id;
        ensure!(
            !id.trim().is_empty(),
            "channel_bindings names a channel without an id"
        );
        ensure!(channels.insert(id), "channel_bindings names {id:?} twice");
    }
    // A session rotates across accounts of its own provider only.
    let defaults = &bot.defaults;
    let mut provider = defaults.provider.as_ref();
    let mut seen = HashSet::new();
    for account_id in &defaults.account_ids {
        let account = accounts
            .get(account_id)
            .with_context(|| format!("defaults: {account_id} is not an account"))?;
        ensure!(
            seen.insert(account_id),
            "defaults: {account_id} is listed twice"
        );
        let provider = provider.get_or_insert(&account.provider);
        ensure!(
            account.provider == **provider,
            "defaults: {account_id} is not a {} account",
            provider.as_str()
        );
    }
    Ok(())
}

/// Validates the `[[mcp_servers]]` entries.
fn resolve_mcp_servers(
    entries: Vec<McpServerFile>,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<Vec<McpServerSettings>> {
    let mut names = HashSet::new();
    entries
        .into_iter()
        .map(|entry| {
            let name = entry.name.clone();
            let server = resolve_mcp_server(entry, env)
                .with_context(|| format!("mcp_servers entry {name:?}"))?;
            ensure!(
                names.insert(server.name.clone()),
                "two mcp_servers entries are named {name:?}"
            );
            Ok(server)
        })
        .collect()
}

/// Validates one `[[mcp_servers]]` entry.
fn resolve_mcp_server(
    entry: McpServerFile,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<McpServerSettings> {
    ensure!(
        is_valid_mcp_server_name(&entry.name),
        "name must be 1 to 64 letters, digits, '-' or '_', and not {:?}",
        herder_protocol::HERDER_MCP_SERVER
    );
    let kind = match (entry.transport, &entry.command, &entry.url) {
        (Some(kind), _, _) => kind,
        (None, Some(_), None) => McpTransportFile::Stdio,
        (None, None, Some(_)) => McpTransportFile::Http,
        _ => bail!("give it a `command` or a `url`"),
    };
    let transport = match kind {
        McpTransportFile::Stdio => {
            ensure!(
                entry.url.is_none() && entry.headers.is_empty(),
                "a stdio server takes no `url` or `headers`"
            );
            let command = entry.command.context("a stdio server needs a `command`")?;
            mcp_command(&command, env)?;
            for (name, value) in &entry.env {
                ensure!(
                    !name.is_empty() && !name.contains(['=', '\0']),
                    "env: {name:?} is not a variable name"
                );
                ensure!(
                    !value.contains("{secret:"),
                    "env: {name}: a variable takes no `{{secret:...}}`; name the secret in \
                     `secrets` instead"
                );
            }
            McpTransport::Stdio {
                command,
                args: entry.args,
                env: entry.env,
                secrets: entry.secrets,
            }
        }
        McpTransportFile::Http | McpTransportFile::Sse => {
            ensure!(
                entry.command.is_none()
                    && entry.args.is_empty()
                    && entry.env.is_empty()
                    && entry.secrets.is_empty(),
                "a server at a URL takes no `command`, `args`, `env` or `secrets`"
            );
            let url = entry.url.context("a server over HTTP needs a `url`")?;
            let parsed = url::Url::parse(&url).with_context(|| format!("url {url:?}"))?;
            ensure!(
                matches!(parsed.scheme(), "http" | "https"),
                "url {url:?} is not http or https"
            );
            for (name, value) in &entry.headers {
                ensure!(
                    !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_graphic() && byte != b':'),
                    "headers: {name:?} is not a header name"
                );
                if let Err(err) = crate::mcp::servers::header_secrets(value) {
                    bail!("headers: {name}: {err}");
                }
            }
            let headers = entry.headers;
            match kind {
                McpTransportFile::Sse => McpTransport::Sse { url, headers },
                _ => McpTransport::Http { url, headers },
            }
        }
    };
    if let Some(project) = &entry.project {
        ensure!(!project.as_str().is_empty(), "project is empty");
    }
    Ok(McpServerSettings {
        name: entry.name,
        enabled: entry.enabled,
        project: entry.project,
        transport,
    })
}

/// The program a stdio MCP server's `command` names: a bare name, looked up on `PATH`, as it
/// is; otherwise a path, with `~/` expanded, that must be absolute.
pub(crate) fn mcp_command(
    command: &str,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    let path = Path::new(command);
    ensure!(!command.is_empty(), "command is empty");
    if path.components().count() == 1 && !command.starts_with('~') {
        return Ok(path.to_owned());
    }
    resolve_path(path, env).context("command")
}

/// Validates the `[hub]` table: a host's says where it replicates to, a hub's what it
/// keeps.
/// What the `[hub]` table says: a host's link, or a hub's retention and CLIProxyAPI.
#[derive(Default)]
struct HubSide {
    hub: Option<HubConfig>,
    retention: Retention,
    hub_web: Option<HubWebConfig>,
    hub_web_settings: Option<WebArtifactSettings>,
    cliproxyapi: Option<String>,
    cliproxyapi_endpoint: Option<String>,
}

fn resolve_hub(mode: Mode, table: Option<HubFile>) -> Result<HubSide> {
    let Some(table) = table else {
        return Ok(HubSide::default());
    };
    if mode == Mode::Hub {
        ensure!(
            table.address.is_none()
                && table.fingerprint.is_none()
                && table.pairing_code.is_none()
                && table.backup.is_none()
                && table.secrets.is_none()
                && table.attachments.is_none()
                && table.attachments_cap.is_none()
                && table.relay.is_none(),
            "a hub does not replicate to another hub; its [hub] table takes \
             archive_retention_days, cliproxyapi, cliproxyapi_endpoint and web only"
        );
        let mut retention = Retention::default();
        if let Some(days) = table.archive_retention_days {
            ensure!(days > 0, "hub.archive_retention_days must be at least 1");
            retention.archive_days = days;
        }
        if let Some(url) = &table.cliproxyapi {
            check_endpoint(url).context("hub.cliproxyapi")?;
        }
        if let Some(url) = &table.cliproxyapi_endpoint {
            ensure!(
                table.cliproxyapi.is_some(),
                "hub.cliproxyapi_endpoint needs hub.cliproxyapi, the proxy it is the address of"
            );
            check_endpoint(url).context("hub.cliproxyapi_endpoint")?;
        }
        return Ok(HubSide {
            hub: None,
            retention,
            hub_web_settings: table.web.as_ref().map(HubWebFile::settings),
            hub_web: table.web.unwrap_or_default().resolve()?,
            cliproxyapi: table.cliproxyapi,
            cliproxyapi_endpoint: table.cliproxyapi_endpoint,
        });
    }
    ensure!(table.web.is_none(), "[hub.web] requires mode = \"hub\"");
    ensure!(
        table.archive_retention_days.is_none()
            && table.cliproxyapi.is_none()
            && table.cliproxyapi_endpoint.is_none(),
        "hub.archive_retention_days, hub.cliproxyapi and hub.cliproxyapi_endpoint are \
         set on the hub, not on a host"
    );
    let (Some(address), Some(fingerprint)) = (table.address, table.fingerprint) else {
        bail!("the [hub] table needs the hub's address and fingerprint");
    };
    ensure!(
        fingerprint.len() == 64 && fingerprint.chars().all(|c| c.is_ascii_hexdigit()),
        "hub.fingerprint must be the 64 hex digits `herder pair` prints"
    );
    let hub = HubConfig {
        backup: table.backup.unwrap_or(true),
        secrets: table.secrets.unwrap_or(true),
        attachments: table.attachments.unwrap_or(false),
        attachments_cap: table.attachments_cap.unwrap_or(DEFAULT_ATTACHMENTS_CAP),
        relay: table.relay.unwrap_or(true),
        ..HubConfig::new(
            hub_address(&address)?,
            fingerprint.to_ascii_lowercase(),
            table.pairing_code,
        )
    };
    Ok(HubSide {
        hub: Some(hub),
        ..HubSide::default()
    })
}

/// `address`, a hub's as written: `host:port`, or the URL of a tunnel to it, with `https`
/// read as `wss` and `http` as `ws`, since a tunnel's hostname is usually copied as a web
/// address.
fn hub_address(address: &str) -> Result<String> {
    let address = address.trim();
    if !address.contains("://") {
        return Ok(address.to_owned());
    }
    tunnel_url(address).map_err(|why| anyhow::anyhow!("hub.address {why}"))
}

/// `address`, where other devices reach a daemon, as written: `host:port`, a host that gets
/// [`DEFAULT_PORT`], or the URL of a tunnel to it ([`tunnel_url`]); as clients save it.
pub(crate) fn remote_address(address: &str) -> std::result::Result<String, String> {
    let address = address.trim();
    if address.contains("://") {
        return tunnel_url(address);
    }
    if address.is_empty() || address.contains(|c: char| c.is_whitespace() || c == '/') {
        return Err(format!("{address:?} is not a host:port or a wss:// URL"));
    }
    if let Ok(socket) = address.parse::<SocketAddr>() {
        return Ok(socket.to_string());
    }
    if let Ok(ip) = address.trim_matches(['[', ']']).parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, DEFAULT_PORT).to_string());
    }
    match address.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !host.contains(':') => {
            match port.parse::<u16>() {
                Ok(port) if port > 0 => Ok(format!("{host}:{port}")),
                _ => Err(format!("{address} has no valid port")),
            }
        }
        Some(_) => Err(format!("{address:?} is not a host:port or a wss:// URL")),
        None => Ok(format!("{address}:{DEFAULT_PORT}")),
    }
}

/// `address`, the URL of a tunnel, with `https` read as `wss` and `http` as `ws` and no `/`
/// path; refused when it names no host, or carries a user, query or fragment.
fn tunnel_url(address: &str) -> std::result::Result<String, String> {
    let mut url =
        url::Url::parse(address).map_err(|err| format!("{address} is not a tunnel URL: {err}"))?;
    let scheme = match url.scheme() {
        "wss" | "https" => "wss",
        "ws" | "http" => "ws",
        _ => {
            return Err(format!(
                "{address} must be host:port, or start with wss:// or https://"
            ));
        }
    };
    if url.set_scheme(scheme).is_err() || url.host_str().is_none_or(str::is_empty) {
        return Err(format!("{address} names no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{address} may not carry a user name or password"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!("{address} may not have a query or fragment"));
    }
    let text = url.as_str();
    Ok(if url.path() == "/" {
        text.trim_end_matches('/').to_owned()
    } else {
        text.to_owned()
    })
}

/// Validates the `[titles]` table.
fn resolve_titles(table: TitlesFile, accounts: &Accounts) -> Result<TitlesConfig> {
    let titles = |provider: &Provider| matches!(provider, Provider::Claude | Provider::Codex);
    let provider = table.provider.map(Provider::from);
    if let Some(provider) = &provider {
        ensure!(
            titles(provider),
            "titles.provider: herder titles sessions with claude or codex, not {}",
            provider.as_str()
        );
    }
    let account = table.account.map(AccountId::new);
    if let Some(id) = &account {
        let config = accounts
            .get(id)
            .with_context(|| format!("titles.account: {id} is not an account"))?;
        ensure!(
            titles(&config.provider),
            "titles.account: herder titles sessions with claude or codex, and {id} is a {} \
             account",
            config.provider.as_str()
        );
        if let Some(provider) = &provider {
            ensure!(
                *provider == config.provider,
                "titles.account: {id} is not a {} account",
                provider.as_str()
            );
        }
    }
    ensure!(
        table
            .model
            .as_ref()
            .is_none_or(|model| !model.trim().is_empty()),
        "titles.model is empty"
    );
    Ok(TitlesConfig {
        enabled: table.enabled,
        provider,
        model: table.model,
        account,
    })
}

/// Validates the `[projects]` table and the `[[project]]` entries.
fn resolve_projects(
    table: ProjectsFile,
    entries: Vec<ProjectFile>,
    accounts: &Accounts,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<ProjectsConfig> {
    let dir = table
        .dir
        .as_deref()
        .unwrap_or(Path::new(DEFAULT_PROJECTS_DIR));
    let dir = resolve_path(dir, env)
        .context("projects.dir")?
        .components()
        .collect();
    let exclude = table
        .exclude
        .iter()
        .map(|path| {
            Ok(resolve_path(path, env)
                .context("projects.exclude")?
                .components()
                .collect())
        })
        .collect::<Result<_>>()?;
    let mut remotes_seen = HashSet::new();
    let mut paths_seen = HashSet::new();
    let entries = entries
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let which = match &entry.name {
                Some(name) => format!("project {name:?}"),
                None => format!("project entry {}", index + 1),
            };
            ensure!(
                !entry.remotes.is_empty() || !entry.paths.is_empty(),
                "{which}: needs remotes or paths"
            );
            let remotes = entry
                .remotes
                .iter()
                .map(|url| {
                    let id = ProjectId::from_remote(url)
                        .with_context(|| format!("{which}: {url:?} is not a remote URL"))?;
                    ensure!(
                        remotes_seen.insert(id.clone()),
                        "{which}: remote {id} is in another entry too"
                    );
                    Ok(id)
                })
                .collect::<Result<_>>()?;
            let paths = entry
                .paths
                .iter()
                .map(|path| {
                    let path =
                        resolve_path(path, env).with_context(|| format!("{which}: paths"))?;
                    // Drops a trailing slash, so the path compares and prints as discovered.
                    let path: PathBuf = path.components().collect();
                    ensure!(
                        paths_seen.insert(path.clone()),
                        "{which}: path {} is in another entry too",
                        path.display()
                    );
                    Ok(path)
                })
                .collect::<Result<_>>()?;
            let default_account = entry.default_account.map(AccountId::new);
            // The hub's accounts come from the hub, not the file: their ids are all there is.
            if let Some(account) = &default_account {
                ensure!(
                    accounts.contains_key(account) || crate::session::is_hub_account(account),
                    "{which}: default_account {account} is not an account"
                );
            }
            if let Some(icon) = &entry.icon {
                ensure!(
                    icon.is_relative(),
                    "{which}: icon must be relative to the project's clone"
                );
            }
            if let Some(colour) = &entry.icon_background {
                ensure!(
                    is_rgb_hex(colour),
                    "{which}: icon_background {colour:?} is not a #rrggbb colour"
                );
            }
            Ok(ProjectEntry {
                name: entry.name,
                remotes,
                paths,
                default_account,
                default_permission_mode: entry.default_permission_mode,
                setup_command: entry.setup_command,
                icon: entry.icon,
                icon_background: entry.icon_background,
                private_artifacts: entry.private_artifacts,
            })
        })
        .collect::<Result<_>>()?;
    let setup_timeout = match table.setup_timeout_secs {
        Some(0) => bail!("projects.setup_timeout_secs must be at least 1"),
        Some(secs) => std::time::Duration::from_secs(secs),
        None => crate::projects::SETUP_TIMEOUT,
    };
    Ok(ProjectsConfig {
        dir,
        setup_timeout,
        exclude,
        entries,
    })
}

/// Appends an `[[accounts]]` entry for `account` to the config file at `path`, creating the
/// file if it does not exist. The file is replaced atomically, and only if it still loads with
/// the new entry as `account_id`: an id or config dir already in use fails, changing nothing.
pub fn append_account(path: &Path, account_id: &AccountId, account: &AccountConfig) -> Result<()> {
    append_account_with_env(path, account_id, account, |key| std::env::var_os(key))
}

pub(crate) fn append_account_with_env(
    path: &Path,
    account_id: &AccountId,
    account: &AccountConfig,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<()> {
    let _write = CONFIG_WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let quote = |text: &str| toml::Value::String(text.to_owned()).to_string();
    let mut entry = format!(
        "[[accounts]]\nid = {}\nprovider = {}\nlabel = {}\n",
        quote(account_id.as_str()),
        quote(account.provider.as_str()),
        quote(&account.label),
    );
    match &account.endpoint {
        Some(endpoint) => {
            entry.push_str(&format!("endpoint = {}\n", quote(&endpoint.url)));
            entry.push_str(&match &endpoint.key {
                EndpointKey::Held(key) => format!("key = {}\n", quote(key.expose())),
                EndpointKey::Secret(secret) => {
                    format!("key_secret = {}\n", quote(&secret.to_string()))
                }
            });
        }
        None => {
            if let Some(dir) = &account.config_dir {
                let dir = dir
                    .to_str()
                    .with_context(|| format!("config dir {} is not UTF-8", dir.display()))?;
                entry.push_str(&format!("config_dir = {}\n", quote(dir)));
            }
        }
    }
    let mut text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(err).with_context(|| format!("reading config file {}", path.display()));
        }
    };
    if !text.is_empty() {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(&entry);
    let file: ConfigFile =
        toml::from_str(&text).with_context(|| format!("adding to {}", path.display()))?;
    let accounts = resolve_accounts(file.accounts, &env)?;
    ensure!(
        accounts.get(account_id) == Some(account),
        "{} does not end in a table the new account can follow",
        path.display()
    );
    write_atomically(path, text.as_bytes())
        .with_context(|| format!("writing config file {}", path.display()))
}

/// What [`set_account_settings`] changes of an account.
pub(crate) struct AccountSettings<'a> {
    /// The new label.
    pub label: &'a str,
    /// A login account's config dir; `None` is the CLI's default one. Must be `None` for an
    /// endpoint account, whose config dir is herder's.
    pub config_dir: Option<&'a str>,
    /// Whether it becomes fallback-only; `None` keeps it.
    pub fallback: Option<bool>,
    /// An endpoint account's new base URL; `None` keeps it.
    pub endpoint: Option<&'a str>,
    /// An endpoint account's new client key, in place of its key secret; `None` keeps it.
    pub key: Option<&'a SecretValue>,
    /// An endpoint account's new key secret, in place of its key; `None` keeps it.
    pub key_secret: Option<&'a SecretRef>,
}

/// Update an account without reading its login files, validating the complete account list
/// before replacing the daemon config. An endpoint or key on a login account, or a config dir
/// on an endpoint account, is refused. The caller serializes this with other account writes.
pub(crate) fn set_account_settings(
    path: &Path,
    account_id: &AccountId,
    previous: &AccountConfig,
    settings: &AccountSettings<'_>,
    may_change_directory: bool,
) -> Result<AccountConfig> {
    let AccountSettings {
        label,
        config_dir,
        fallback,
        endpoint,
        key,
        key_secret,
    } = *settings;
    ensure!(
        key.is_none() || key_secret.is_none(),
        "a key or a key secret, not both"
    );
    if previous.endpoint.is_some() {
        ensure!(
            config_dir.is_none(),
            "an endpoint account's config dir is herder's own; it takes none"
        );
    } else {
        ensure!(
            endpoint.is_none() && key.is_none() && key_secret.is_none(),
            "a login account has no endpoint or key"
        );
    }
    let _write = CONFIG_WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ensure!(!label.trim().is_empty(), "account label must not be empty");
    let text = std::fs::read_to_string(path)?;
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let table = doc
        .get_mut("accounts")
        .and_then(toml_edit::Item::as_array_of_tables_mut)
        .and_then(|entries| {
            entries.iter_mut().find(|entry| {
                entry.get("id").and_then(toml_edit::Item::as_str) == Some(account_id.as_str())
            })
        })
        .context("account no longer exists in the daemon config")?;
    ensure!(
        table.get("provider").and_then(toml_edit::Item::as_str) == Some(previous.provider.as_str()),
        "account provider changed on disk; restart the daemon first"
    );
    table.insert("label", toml_edit::value(label.trim()));
    if previous.endpoint.is_none() {
        match config_dir {
            Some(dir) => {
                table.insert("config_dir", toml_edit::value(dir));
            }
            None => {
                table.remove("config_dir");
            }
        }
    }
    if let Some(endpoint) = endpoint {
        table.insert("endpoint", toml_edit::value(endpoint));
    }
    if let Some(key) = key {
        table.insert("key", toml_edit::value(key.expose()));
        table.remove("key_secret");
    }
    if let Some(secret) = key_secret {
        table.insert("key_secret", toml_edit::value(secret.to_string()));
        table.remove("key");
    }
    match fallback {
        Some(true) => {
            table.insert("fallback", toml_edit::value(true));
        }
        Some(false) => {
            table.remove("fallback");
        }
        None => {}
    }
    let text = doc.to_string();
    let file: ConfigFile = toml::from_str(&text)?;
    let accounts = resolve_accounts(file.accounts, &|key| std::env::var_os(key))?;
    let account = accounts
        .get(account_id)
        .context("account disappeared from config")?
        .clone();
    ensure!(
        may_change_directory || account.config_dir == previous.config_dir,
        "archive all sessions on this machine before changing a login directory"
    );
    write_atomically(path, text.as_bytes())?;
    Ok(account)
}

/// Removes the `[[accounts]]` entry of `account_id` from the config file at `path`, keeping the
/// rest of the file as written; its config dir is left alone. Only a file that still loads
/// replaces it, so an account a project, a bot or the titles name stays, failing.
pub(crate) fn remove_account(path: &Path, account_id: &AccountId) -> Result<()> {
    edit_file(path, |doc, _| {
        let entries = doc
            .get_mut("accounts")
            .and_then(toml_edit::Item::as_array_of_tables_mut)
            .with_context(|| format!("{} has no [[accounts]] entries", path.display()))?;
        let before = entries.len();
        entries.retain(|entry| {
            entry.get("id").and_then(toml_edit::Item::as_str) != Some(account_id.as_str())
        });
        ensure!(
            entries.len() < before,
            "{} has no account {account_id}",
            path.display()
        );
        Ok(())
    })?;
    Ok(())
}

/// Removes the `[[accounts]]` entries of the keys of `replaced` from the config file at
/// `path`, and points every `[[project]]` `default_account` naming one at its value, the hub
/// login that takes its place; returns the projects as the file now resolves them. The rest
/// of the file is kept as written. A bot or the titles naming a removed account fail to load,
/// so the file stays as it was.
pub(crate) fn use_hub_accounts(
    path: &Path,
    replaced: &BTreeMap<AccountId, AccountId>,
) -> Result<ProjectsConfig> {
    edit_config(path, |doc, _| {
        if let Some(entries) = doc
            .get_mut("accounts")
            .and_then(toml_edit::Item::as_array_of_tables_mut)
        {
            entries.retain(|entry| {
                let id = entry.get("id").and_then(toml_edit::Item::as_str);
                !id.is_some_and(|id| replaced.contains_key(&AccountId::new(id)))
            });
        }
        if let Some(entries) = doc
            .get_mut("project")
            .and_then(toml_edit::Item::as_array_of_tables_mut)
        {
            for entry in entries.iter_mut() {
                let named = entry
                    .get("default_account")
                    .and_then(toml_edit::Item::as_str)
                    .and_then(|id| replaced.get(&AccountId::new(id)));
                if let Some(hub) = named {
                    entry.insert("default_account", toml_edit::value(hub.as_str()));
                }
            }
        }
        Ok(())
    })
}

/// The `[projects]` table and `[[project]]` entries of the config file at `path`, resolved as
/// [`Config::load`] resolves them; the defaults when the file does not exist.
pub fn read_projects(path: &Path) -> Result<ProjectsConfig> {
    let env = |key: &str| std::env::var_os(key);
    let file = read(path)?.unwrap_or_default();
    let accounts = resolve_accounts(file.accounts, &env)?;
    resolve_projects(file.projects, file.project, &accounts, &env)
}

/// Adds `clone` to the paths of the `[[project]]` entry `entry` of the config file at `path`,
/// counted in file order, or declares it in a new entry when `None`, and takes it out of
/// `[projects] exclude`; returns the projects as the file now resolves them. See
/// [`edit_config`].
pub fn add_project(path: &Path, entry: Option<usize>, clone: &Path) -> Result<ProjectsConfig> {
    let clone = clone
        .to_str()
        .with_context(|| format!("{} is not UTF-8", clone.display()))?
        .to_owned();
    edit_config(path, |doc, env| {
        // A clone of a removed project comes back.
        if let Some(exclude) = doc
            .get_mut("projects")
            .and_then(|table| table.get_mut("exclude"))
            .and_then(toml_edit::Item::as_array_mut)
        {
            exclude.retain(|path| !names(path, Path::new(&clone), env));
        }
        let paths = project_table(doc, entry, path)?
            .entry("paths")
            .or_insert_with(|| toml_edit::value(toml_edit::Array::new()))
            .as_array_mut()
            .context("its paths are not an array")?;
        paths.push(clone);
        Ok(())
    })
}

/// Removes the clones `clones` of a project, as discovery found them, from the config file at
/// `path`: drops them from the `paths` of every `[[project]]` entry, and each entry that is
/// left with neither `remotes` nor `paths`, and adds them to `[projects] exclude`; returns the
/// projects as the file now resolves them. The rest of the file is kept as written, and only
/// a file that still loads replaces it.
pub fn remove_project(path: &Path, clones: &[PathBuf]) -> Result<ProjectsConfig> {
    let clones = clones
        .iter()
        .map(|clone| {
            clone
                .to_str()
                .with_context(|| format!("{} is not UTF-8", clone.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    edit_config(path, |doc, env| {
        let removed = |value: &toml_edit::Value| {
            clones
                .iter()
                .any(|clone| names(value, Path::new(clone), env))
        };
        if let Some(entries) = doc
            .get_mut("project")
            .and_then(toml_edit::Item::as_array_of_tables_mut)
        {
            for table in entries.iter_mut() {
                if let Some(paths) = table
                    .get_mut("paths")
                    .and_then(toml_edit::Item::as_array_mut)
                {
                    paths.retain(|path| !removed(path));
                }
            }
            entries.retain(|table| {
                let empty = |key| {
                    table
                        .get(key)
                        .and_then(toml_edit::Item::as_array)
                        .is_none_or(toml_edit::Array::is_empty)
                };
                !(empty("remotes") && empty("paths"))
            });
        }
        let exclude = doc
            .entry("projects")
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .context("projects is not a table")?
            .entry("exclude")
            .or_insert(toml_edit::value(toml_edit::Array::new()))
            .as_array_mut()
            .context("projects.exclude is not an array")?;
        for clone in &clones {
            if !exclude
                .iter()
                .any(|path| names(path, Path::new(clone), env))
            {
                exclude.push(*clone);
            }
        }
        Ok(())
    })
}

/// Whether `text` is a colour as `#rrggbb`, in either case.
pub fn is_rgb_hex(text: &str) -> bool {
    text.strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether the path string `value` of the config file names `path`, once resolved.
fn names(value: &toml_edit::Value, path: &Path, env: &dyn Fn(&str) -> Option<OsString>) -> bool {
    value
        .as_str()
        .and_then(|text| resolve_path(Path::new(text), &env).ok())
        .is_some_and(|resolved| resolved.components().eq(path.components()))
}

/// A project's settings as a client sets them; `None` leaves a setting out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectSettings {
    /// Display name; the last segment of the project id when absent.
    pub name: Option<String>,
    /// Permission mode new sessions start in when none is given.
    pub default_permission_mode: Option<PermissionMode>,
    /// Account new sessions use when none is given.
    pub default_account: Option<AccountId>,
    /// Shell command run in each new worktree.
    pub setup_command: Option<String>,
    /// Colour drawn behind the project's icon, as `#rrggbb`.
    pub icon_background: Option<String>,
    /// Keep the artifacts the project's sessions publish private.
    pub private_artifacts: bool,
}

/// Replaces the settings of the `[[project]]` entry `entry` of the config file at `path`,
/// counted in file order, or adds an entry declaring `clone` with them when `None`; returns
/// the projects as the file now resolves them. See [`edit_config`].
pub fn set_project_settings(
    path: &Path,
    entry: Option<usize>,
    clone: &Path,
    settings: &ProjectSettings,
) -> Result<ProjectsConfig> {
    let clone = clone
        .to_str()
        .with_context(|| format!("{} is not UTF-8", clone.display()))?
        .to_owned();
    edit_config(path, |doc, _| {
        let table = project_table(doc, entry, path)?;
        if entry.is_none() {
            table.insert(
                "paths",
                toml_edit::value(toml_edit::Array::from_iter([clone])),
            );
        }
        let mode = settings.default_permission_mode.map(|mode| match mode {
            PermissionMode::ReadOnly => "read_only",
            PermissionMode::Ask => "ask",
            PermissionMode::AutoEdit => "auto_edit",
            PermissionMode::FullAccess => "full_access",
        });
        let account = settings.default_account.as_ref().map(AccountId::as_str);
        for (key, value) in [
            ("name", settings.name.as_deref()),
            ("default_permission_mode", mode),
            ("default_account", account),
            ("setup_command", settings.setup_command.as_deref()),
            ("icon_background", settings.icon_background.as_deref()),
        ] {
            match value {
                Some(value) => {
                    table.insert(key, toml_edit::value(value));
                }
                None => {
                    table.remove(key);
                }
            }
        }
        if settings.private_artifacts {
            table.insert("private_artifacts", toml_edit::value(true));
        } else {
            table.remove("private_artifacts");
        }
        Ok(())
    })
}

/// Sets the `[hub]` table of the config file at `path` to `hub`, or removes it when
/// `None`; the rest of the file is kept as written, and only a file that still loads replaces
/// it. A `pairing_code` is never written: the host is paired by the time it is kept.
pub fn set_hub(path: &Path, hub: Option<&HubConfig>) -> Result<()> {
    edit_config(path, |doc, _| {
        match hub {
            Some(hub) => {
                let mut table = toml_edit::Table::new();
                table.insert("address", toml_edit::value(hub.address.as_str()));
                table.insert("fingerprint", toml_edit::value(hub.fingerprint.as_str()));
                table.insert("backup", toml_edit::value(hub.backup));
                table.insert("secrets", toml_edit::value(hub.secrets));
                if hub.attachments {
                    table.insert("attachments", toml_edit::value(true));
                }
                if hub.attachments_cap != DEFAULT_ATTACHMENTS_CAP {
                    let cap = i64::try_from(hub.attachments_cap).unwrap_or(i64::MAX);
                    table.insert("attachments_cap", toml_edit::value(cap));
                }
                if !hub.relay {
                    table.insert("relay", toml_edit::value(false));
                }
                doc.insert("hub", toml_edit::Item::Table(table));
            }
            None => {
                doc.remove("hub");
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Sets `backup` and `secrets` of the `[hub]` table of the config file at `path`, which has
/// one, keeping the rest of the file as written; only a file that still loads replaces it.
pub fn set_hub_switches(path: &Path, backup: bool, secrets: bool) -> Result<()> {
    edit_file(path, |doc, _| {
        ensure!(doc.contains_table("hub"), "the config has no [hub] table");
        let mut edit = Edit { doc, path };
        edit.set(&["hub"], "backup", Some(backup.into()))?;
        edit.set(&["hub"], "secrets", Some(secrets.into()))
    })?;
    Ok(())
}

/// Puts `bot` in the config file at `path`: replaces the `[[bots]]` entry with its id, in its
/// place, or appends one. The rest of the file is kept as written, and only a file that still
/// loads replaces it. Returns the bots as the new file has them.
pub fn put_bot(path: &Path, bot: &Bot) -> Result<Vec<Bot>> {
    let table = bot_table(bot)?;
    let config = edit_file(path, |doc, _| {
        let entries = bots_mut(doc, path)?;
        let id = Some(bot.bot_id.as_str());
        let index = entries
            .iter()
            .position(|entry| entry.get("bot_id").and_then(toml_edit::Item::as_str) == id);
        match index.and_then(|index| entries.get_mut(index)) {
            Some(entry) => *entry = table,
            None => entries.push(table),
        }
        Ok(())
    })?;
    Ok(config.bots)
}

/// Removes the `[[bots]]` entry of `bot_id` from the config file at `path`, as [`put_bot`]
/// edits it; `false`, changing nothing, when there is none.
pub fn remove_bot(path: &Path, bot_id: &BotId) -> Result<bool> {
    let mut found = false;
    edit_file(path, |doc, _| {
        let entries = bots_mut(doc, path)?;
        let before = entries.len();
        entries.retain(|entry| {
            entry.get("bot_id").and_then(toml_edit::Item::as_str) != Some(bot_id.as_str())
        });
        found = entries.len() != before;
        if entries.is_empty() {
            doc.remove("bots");
        }
        Ok(())
    })?;
    Ok(found)
}

/// The `[[bots]]` entries of `doc`, the config file at `path`; added when it has none.
fn bots_mut<'a>(
    doc: &'a mut toml_edit::DocumentMut,
    path: &Path,
) -> Result<&'a mut toml_edit::ArrayOfTables> {
    doc.entry("bots")
        .or_insert(toml_edit::Item::ArrayOfTables(
            toml_edit::ArrayOfTables::new(),
        ))
        .as_array_of_tables_mut()
        .with_context(|| format!("bots in {} is not an array of tables", path.display()))
}

/// `bot` as a `[[bots]]` entry, leaving out what is at its default.
fn bot_table(bot: &Bot) -> Result<toml_edit::Table> {
    let text = toml::to_string(bot).context("writing the bot as TOML")?;
    let mut table = text
        .parse::<toml_edit::DocumentMut>()
        .context("reading the bot back as TOML")?
        .as_table()
        .clone();
    if table
        .get("defaults")
        .and_then(toml_edit::Item::as_table_like)
        .is_some_and(toml_edit::TableLike::is_empty)
    {
        table.remove("defaults");
    }
    table.decor_mut().clear();
    unplace(&mut table);
    Ok(table)
}

/// Forgets where `table` and the tables under it were in the document they were parsed from,
/// so each renders under its parent wherever it is inserted.
fn unplace(table: &mut toml_edit::Table) {
    table.set_position(None);
    for (_, item) in table.iter_mut() {
        match item {
            toml_edit::Item::Table(table) => unplace(table),
            toml_edit::Item::ArrayOfTables(tables) => tables.iter_mut().for_each(unplace),
            _ => {}
        }
    }
}

/// Writes `work` as the `[hub_work]` table of the config file at `path`, keeping the rest of
/// the file as written. Only a file that still loads replaces it.
pub fn set_hub_work(path: &Path, work: HubWorkConfig) -> Result<()> {
    edit_file(path, |doc, _| {
        let mut edit = Edit { doc, path };
        let mode = match work.max_permission {
            PermissionMode::ReadOnly => "read_only",
            PermissionMode::Ask => "ask",
            PermissionMode::AutoEdit => "auto_edit",
            PermissionMode::FullAccess => "full_access",
        };
        edit.set(&["hub_work"], "max_permission", Some(mode.into()))?;
        edit.set(&["hub_work"], "always_on", Some(work.always_on.into()))
    })?;
    Ok(())
}

/// Changes the config file at `path` from the settings `old` it holds to `new`: only the keys
/// whose value changed are written, keeping a comment after each, so the file keeps every key
/// it leaves at its default and the rest as written. A key set back to its default stays in
/// the file; an optional one cleared is removed. Only a file that still loads replaces it.
/// Returns the configuration the new file resolves to.
pub fn set_settings(path: &Path, old: &DaemonSettings, new: &DaemonSettings) -> Result<Config> {
    edit_file(path, |doc, _| {
        let mut edit = Edit { doc, path };
        if old.listen != new.listen {
            // One address stays a plain string, as most files write it.
            let listen = match new.listen.as_slice() {
                [one] => one.as_str().into(),
                many => toml_edit::Array::from_iter(many).into(),
            };
            edit.set(&[], "listen", Some(listen))?;
        }
        if old.public_addresses != new.public_addresses {
            let public = (!new.public_addresses.is_empty())
                .then(|| toml_edit::Array::from_iter(&new.public_addresses).into());
            edit.set(&[], "public_addresses", public)?;
        }
        if old.log.level != new.log.level {
            edit.set(&["log"], "level", Some(new.log.level.as_str().into()))?;
        }
        if old.log.format != new.log.format {
            let format = match new.log.format {
                herder_protocol::LogFormat::Pretty => "pretty",
                herder_protocol::LogFormat::Json => "json",
            };
            edit.set(&["log"], "format", Some(format.into()))?;
        }
        for provider in old
            .binaries
            .iter()
            .chain(&new.binaries)
            .map(|b| &b.provider)
        {
            let binary = |settings: &DaemonSettings| {
                settings
                    .binaries
                    .iter()
                    .find(|binary| binary.provider == *provider)
                    .map(|binary| binary.binary.clone())
            };
            let (was, is) = (binary(old), binary(new));
            if was != is {
                edit.set(
                    &["providers", provider.as_str()],
                    "binary",
                    is.map(Into::into),
                )?;
            }
        }
        if old.failover.pin != new.failover.pin {
            edit.set(&["failover"], "pin", Some(new.failover.pin.into()))?;
        }
        let (was, is) = (&old.titles, &new.titles);
        if was.enabled != is.enabled {
            edit.set(&["titles"], "enabled", Some(is.enabled.into()))?;
        }
        if was.provider != is.provider {
            let provider = is.provider.as_ref().map(|p| p.as_str().into());
            edit.set(&["titles"], "provider", provider)?;
        }
        if was.model != is.model {
            edit.set(&["titles"], "model", is.model.as_deref().map(Into::into))?;
        }
        if was.account != is.account {
            let account = is.account.as_ref().map(|id| id.as_str().into());
            edit.set(&["titles"], "account", account)?;
        }
        let (was, is) = (&old.follow_ups, &new.follow_ups);
        if was.pr_events != is.pr_events {
            edit.set(&["follow_ups"], "pr_events", Some(is.pr_events.into()))?;
        }
        if was.stall_after_secs != is.stall_after_secs {
            let secs = int(is.stall_after_secs)?;
            edit.set(&["follow_ups"], "stall_after_secs", Some(secs))?;
        }
        if was.max_stall_nudges != is.max_stall_nudges {
            let nudges = int(is.max_stall_nudges)?;
            edit.set(&["follow_ups"], "max_stall_nudges", Some(nudges))?;
        }
        let (was, is) = (&old.telemetry, &new.telemetry);
        if was.enabled != is.enabled {
            edit.set(&["telemetry"], "enabled", Some(is.enabled.into()))?;
        }
        if was.dsn != is.dsn {
            edit.set(&["telemetry"], "dsn", is.dsn.as_deref().map(Into::into))?;
        }
        let (was, is) = (&old.resources, &new.resources);
        for (key, changed, value) in [
            (
                "memory_max_percent",
                was.memory_max_percent != is.memory_max_percent,
                int(is.memory_max_percent)?,
            ),
            (
                "memory_high_percent",
                was.memory_high_percent != is.memory_high_percent,
                int(is.memory_high_percent)?,
            ),
            (
                "cpu_weight",
                was.cpu_weight != is.cpu_weight,
                int(is.cpu_weight)?,
            ),
            (
                "child_cpu_weight",
                was.child_cpu_weight != is.child_cpu_weight,
                int(is.child_cpu_weight)?,
            ),
            ("nice", was.nice != is.nice, int(is.nice)?),
            (
                "min_memory_available_mib",
                was.min_memory_available_mib != is.min_memory_available_mib,
                int(is.min_memory_available_mib)?,
            ),
            (
                "max_memory_pressure",
                was.max_memory_pressure != is.max_memory_pressure,
                int(is.max_memory_pressure)?,
            ),
            (
                "max_load_percent",
                was.max_load_percent != is.max_load_percent,
                int(is.max_load_percent)?,
            ),
        ] {
            if changed {
                edit.set(&["resources"], key, Some(value))?;
            }
        }
        if was.max_turns != is.max_turns {
            let max_turns = is.max_turns.map(int).transpose()?;
            edit.set(&["resources"], "max_turns", max_turns)?;
        }
        let (was, is) = (&old.projects, &new.projects);
        if was.dir != is.dir {
            edit.set(&["projects"], "dir", Some(is.dir.as_str().into()))?;
        }
        if was.exclude != is.exclude {
            let exclude = toml_edit::Array::from_iter(&is.exclude);
            edit.set(&["projects"], "exclude", Some(exclude.into()))?;
        }
        if was.setup_timeout_secs != is.setup_timeout_secs {
            let secs = int(is.setup_timeout_secs)?;
            edit.set(&["projects"], "setup_timeout_secs", Some(secs))?;
        }
        let (was, is) = (&old.backup, &new.backup);
        if was.attachments != is.attachments {
            edit.set(&["hub"], "attachments", Some(is.attachments.into()))?;
        }
        if was.attachments_cap != is.attachments_cap {
            let cap = int(is.attachments_cap)?;
            edit.set(&["hub"], "attachments_cap", Some(cap))?;
        }
        if was.archive_retention_days != is.archive_retention_days {
            let days = int(is.archive_retention_days)?;
            edit.set(&["hub"], "archive_retention_days", Some(days))?;
        }
        if old.mcp_servers != new.mcp_servers {
            set_mcp_servers(edit.doc, &old.mcp_servers, &new.mcp_servers, path)?;
        }
        Ok(())
    })
}

/// Replaces the `[[mcp_servers]]` entries of `doc`, which resolve to `old`, with `new`. An
/// entry `new` keeps unchanged stays as written, comments and all.
fn set_mcp_servers(
    doc: &mut toml_edit::DocumentMut,
    old: &[McpServerSettings],
    new: &[McpServerSettings],
    path: &Path,
) -> Result<()> {
    let written = match doc.get("mcp_servers") {
        Some(item) => item
            .as_array_of_tables()
            .with_context(|| {
                format!(
                    "mcp_servers in {} is not an array of tables",
                    path.display()
                )
            })?
            .iter()
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    let mut entries = toml_edit::ArrayOfTables::new();
    for server in new {
        let kept = old
            .iter()
            .position(|was| was == server)
            .and_then(|index| written.get(index).cloned());
        entries.push(kept.unwrap_or_else(|| mcp_server_table(server)));
    }
    if entries.is_empty() {
        doc.remove("mcp_servers");
    } else {
        doc.insert("mcp_servers", toml_edit::Item::ArrayOfTables(entries));
    }
    Ok(())
}

/// `server` as an `[[mcp_servers]]` entry, leaving out what is at its default.
fn mcp_server_table(server: &McpServerSettings) -> toml_edit::Table {
    fn map(map: &HashMap<String, String>) -> toml_edit::InlineTable {
        let mut sorted: Vec<_> = map.iter().collect();
        sorted.sort();
        sorted
            .into_iter()
            .map(|(key, value)| (key.as_str(), toml_edit::Value::from(value.as_str())))
            .collect()
    }
    let mut table = toml_edit::Table::new();
    table.insert("name", toml_edit::value(server.name.as_str()));
    if !server.enabled {
        table.insert("enabled", toml_edit::value(false));
    }
    if let Some(project) = &server.project {
        table.insert("project", toml_edit::value(project.as_str()));
    }
    match &server.transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            secrets,
        } => {
            table.insert("command", toml_edit::value(command.as_str()));
            if !args.is_empty() {
                table.insert("args", toml_edit::value(toml_edit::Array::from_iter(args)));
            }
            if !env.is_empty() {
                table.insert("env", toml_edit::value(map(env)));
            }
            if !secrets.is_empty() {
                let secrets = secrets.iter().map(ToString::to_string);
                table.insert(
                    "secrets",
                    toml_edit::value(toml_edit::Array::from_iter(secrets)),
                );
            }
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            table.insert("url", toml_edit::value(url.as_str()));
            if matches!(server.transport, McpTransport::Sse { .. }) {
                table.insert("transport", toml_edit::value("sse"));
            }
            if !headers.is_empty() {
                table.insert("headers", toml_edit::value(map(headers)));
            }
        }
    }
    table
}

/// `value` as a TOML integer.
fn int<T: TryInto<i64>>(value: T) -> Result<toml_edit::Value> {
    let value: i64 = value
        .try_into()
        .map_err(|_| anyhow::anyhow!("a value is too large for the config file"))?;
    Ok(value.into())
}

/// Edits keys of the config file at `path`, parsed as `doc`.
struct Edit<'a> {
    doc: &'a mut toml_edit::DocumentMut,
    path: &'a Path,
}

impl Edit<'_> {
    /// Sets `key` of the table at `tables` to `value`, keeping the comments around the value
    /// it replaces, or removes it when `None`; adds missing tables, and removes a table the
    /// removal leaves empty.
    fn set(&mut self, tables: &[&str], key: &str, value: Option<toml_edit::Value>) -> Result<()> {
        let path = self.path;
        let mut table = self.doc.as_table_mut() as &mut dyn toml_edit::TableLike;
        for (depth, name) in tables.iter().enumerate() {
            if value.is_none() && !table.contains_key(name) {
                return Ok(());
            }
            let mut new = toml_edit::Table::new();
            // `[providers.claude]` needs no `[providers]` header of its own.
            new.set_implicit(depth + 1 < tables.len());
            table = table
                .entry(name)
                .or_insert(toml_edit::Item::Table(new))
                .as_table_like_mut()
                .with_context(|| {
                    format!(
                        "{} in {} is not a table",
                        tables[..=depth].join("."),
                        path.display()
                    )
                })?;
        }
        match value {
            // Replaced in place, so comments on the line above the key stay too.
            Some(mut value) => match table.get_mut(key).and_then(toml_edit::Item::as_value_mut) {
                Some(previous) => {
                    *value.decor_mut() = previous.decor().clone();
                    *previous = value;
                }
                None => {
                    table.insert(key, toml_edit::Item::Value(value));
                }
            },
            None => {
                table.remove(key);
                if table.is_empty()
                    && let Some((last, parents)) = tables.split_last()
                {
                    self.remove_empty(parents, last);
                }
            }
        }
        Ok(())
    }

    /// Removes the empty table `name` under `parents`.
    fn remove_empty(&mut self, parents: &[&str], name: &str) {
        let mut table = self.doc.as_table_mut() as &mut dyn toml_edit::TableLike;
        for parent in parents {
            match table
                .get_mut(parent)
                .and_then(toml_edit::Item::as_table_like_mut)
            {
                Some(next) => table = next,
                None => return,
            }
        }
        table.remove(name);
    }
}

/// The `[[project]]` entry `entry` of `doc`, the config file at `path`, counted in file order,
/// or a new entry appended when `None`.
fn project_table<'a>(
    doc: &'a mut toml_edit::DocumentMut,
    entry: Option<usize>,
    path: &Path,
) -> Result<&'a mut toml_edit::Table> {
    let entries = doc
        .entry("project")
        .or_insert(toml_edit::Item::ArrayOfTables(
            toml_edit::ArrayOfTables::new(),
        ))
        .as_array_of_tables_mut()
        .with_context(|| format!("project in {} is not an array of tables", path.display()))?;
    match entry {
        Some(index) => entries
            .get_mut(index)
            .with_context(|| format!("{} has no project entry {}", path.display(), index + 1)),
        None => {
            entries.push(toml_edit::Table::new());
            let last = entries.len() - 1;
            entries
                .get_mut(last)
                .context("the new project entry is gone")
        }
    }
}

/// Rewrites the config file at `path` with `edit` applied, keeping the rest of the file as
/// written; creates the file when it does not exist. `edit` gets the environment paths in the
/// file resolve with. The file is replaced atomically, and only if it still loads: an edit that
/// breaks it, such as a path another entry has, fails and changes nothing. Returns the projects
/// as the new file resolves them.
fn edit_config(
    path: &Path,
    edit: impl FnOnce(&mut toml_edit::DocumentMut, &dyn Fn(&str) -> Option<OsString>) -> Result<()>,
) -> Result<ProjectsConfig> {
    Ok(edit_file(path, edit)?.projects)
}

/// Edits the config file at `path` as [`edit_config`] does, returning the whole configuration
/// the new file resolves to.
fn edit_file(
    path: &Path,
    edit: impl FnOnce(&mut toml_edit::DocumentMut, &dyn Fn(&str) -> Option<OsString>) -> Result<()>,
) -> Result<Config> {
    let _write = CONFIG_WRITE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let env = |key: &str| std::env::var_os(key);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(err).with_context(|| format!("reading config file {}", path.display()));
        }
    };
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("parsing config file {}", path.display()))?;
    edit(&mut doc, &env)?;
    let text = doc.to_string();
    let file: ConfigFile =
        toml::from_str(&text).with_context(|| format!("changing {}", path.display()))?;
    let config = resolve(path.to_owned(), file, &env)?;
    write_atomically(path, text.as_bytes())
        .with_context(|| format!("writing config file {}", path.display()))?;
    Ok(config)
}

/// Replaces `path` with `data` through a temporary file in its directory, which is created if
/// needed; a new file is owner-only, an existing one keeps its permissions.
pub(crate) fn write_atomically(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mode = match std::fs::metadata(path) {
        Ok(meta) => meta.permissions().mode() & 0o7777,
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0o600,
        Err(err) => return Err(err),
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.herder-tmp"));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        // `mode` is masked by the umask on create; set it exactly.
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(data)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Where `provider`'s CLI keeps the login it uses without a config dir, when pointing its config
/// dir variable there is another login: `~/.claude` for Claude, whose default login keeps its
/// settings in `~/.claude.json` instead.
pub(crate) fn default_login_dir(
    provider: &Provider,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<PathBuf>> {
    if *provider != Provider::Claude {
        return Ok(None);
    }
    resolve_path(Path::new("~/.claude"), env).map(Some)
}

/// Validates the `[[accounts]]` entries and resolves their config dirs.
fn resolve_accounts(
    entries: Vec<AccountFile>,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<Accounts> {
    let mut accounts = Accounts::new();
    let mut logins = HashSet::new();
    for entry in entries {
        let id = entry.id;
        ensure!(
            !accounts.contains_key(&AccountId::new(&id)),
            "account id {id} is used twice"
        );
        ensure!(valid_id(&id), "account id {id:?} {ID_RULE}");
        let provider = supported(entry.provider).with_context(|| format!("account {id}"))?;
        let key = match (entry.key, entry.key_secret) {
            (Some(_), Some(_)) => bail!("account {id}: a key or a key_secret, not both"),
            (Some(key), None) => Some(EndpointKey::Held(
                SecretValue::new(key)
                    .with_context(|| format!("account {id}: key must not be empty"))?,
            )),
            (None, Some(secret)) => {
                Some(EndpointKey::Secret(secret.parse().map_err(
                    |err: String| anyhow::anyhow!("account {id}: key_secret: {err}"),
                )?))
            }
            (None, None) => None,
        };
        let endpoint = match (entry.endpoint, key) {
            (Some(url), Some(key)) => {
                ensure!(
                    ENDPOINT_PROVIDERS.contains(&provider),
                    "account {id}: only claude and codex accounts can have an endpoint"
                );
                ensure!(
                    entry.config_dir.is_none(),
                    "account {id}: an endpoint account's config dir is herder's own; \
                     omit config_dir"
                );
                check_endpoint(&url).with_context(|| format!("account {id}: endpoint"))?;
                Some(Endpoint { url, key })
            }
            (None, None) => None,
            (Some(_), None) => bail!("account {id}: an endpoint needs its client key"),
            (None, Some(_)) => bail!("account {id}: a key needs its endpoint"),
        };
        let config_dir = match &endpoint {
            Some(_) => Some(endpoint_dir(&provider, &AccountId::new(&id), env)?),
            None => entry
                .config_dir
                .map(|dir| resolve_path(&dir, env))
                .transpose()
                .with_context(|| format!("account {id}: config_dir"))?,
        };
        if let Some(dir) = &config_dir {
            ensure!(
                !dir.exists() || dir.is_dir(),
                "account {id}: config_dir {} is not a directory",
                dir.display()
            );
            ensure!(
                default_login_dir(&provider, env)?.as_ref() != Some(dir),
                "account {id}: config_dir {} is where {} keeps its default login, \
                 which its config dir variable does not reach; omit config_dir to use it",
                dir.display(),
                provider.as_str()
            );
        }
        ensure!(
            logins.insert((provider.clone(), config_dir.clone())),
            "account {id}: another {} account already uses {}",
            provider.as_str(),
            config_dir
                .as_ref()
                .map_or("the default location".to_owned(), |dir| dir
                    .display()
                    .to_string())
        );
        let account = AccountConfig {
            provider,
            label: entry.label.unwrap_or_else(|| id.clone()),
            config_dir,
            fallback: entry.fallback,
            endpoint,
        };
        accounts.insert(AccountId::new(id), account);
    }
    Ok(accounts)
}

/// The providers whose accounts can run against an endpoint instead of a login.
pub(crate) const ENDPOINT_PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];

/// Whether `url` can be an endpoint: an `http` or `https` URL with a host.
pub(crate) fn check_endpoint(url: &str) -> Result<()> {
    let parsed = url::Url::parse(url).with_context(|| format!("{url:?} is not a URL"))?;
    ensure!(
        matches!(parsed.scheme(), "http" | "https") && parsed.host().is_some(),
        "{url:?} is not an http or https URL"
    );
    Ok(())
}

/// The config dir herder runs endpoint account `account_id`'s CLI in, where a login account of
/// the same id would be added by default.
pub(crate) fn endpoint_dir(
    provider: &Provider,
    account_id: &AccountId,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    resolve_path(
        Path::new(&format!("~/.{}-{account_id}", provider.as_str())),
        env,
    )
}

// All daemon config mutations share this lock, including project edits and login completion.
static CONFIG_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// What an account id may contain.
pub(crate) const ID_RULE: &str = "must be letters, digits, '-', '_' or '.'";

/// Whether `id` may name an account: see [`ID_RULE`].
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Validates the `[providers.<name>]` tables into the binary each provider runs and, where it
/// names one, the [`Cli`] that binary is.
fn resolve_providers(
    tables: BTreeMap<String, ProviderFile>,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<(HashMap<Provider, PathBuf>, HashMap<Provider, Cli>)> {
    let mut binaries = HashMap::new();
    let mut clis = HashMap::new();
    for (name, table) in tables {
        let provider = supported(name)?;
        let binary = if table.binary.components().count() == 1 {
            // A bare name, looked up on `PATH`.
            table.binary
        } else {
            resolve_path(&table.binary, env)
                .with_context(|| format!("providers.{}.binary", provider.as_str()))?
        };
        if let Some(compat) = table.compat {
            ensure!(
                provider == Provider::Claude,
                "providers.{}: only claude runs a compat CLI",
                provider.as_str()
            );
            let cli = match compat {
                Compat::Qodercli => Cli::Qoder,
            };
            clis.insert(provider.clone(), cli);
        }
        binaries.insert(provider, binary);
    }
    Ok((binaries, clis))
}

/// The provider named `name`, if herder can run its sessions.
fn supported(name: String) -> Result<Provider> {
    let provider = Provider::from(name);
    ensure!(
        accounts::runs(&provider),
        "herder cannot run {} sessions; the providers are {}",
        provider.as_str(),
        accounts::PROVIDERS
            .map(|p| p.as_str().to_owned())
            .join(", ")
    );
    Ok(provider)
}

/// `path` with a leading `~/` replaced by `$HOME`; it must then be absolute.
pub(crate) fn resolve_path(
    path: &Path,
    env: &impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    let path = match path.strip_prefix("~") {
        Ok(rest) => match env("HOME").map(PathBuf::from) {
            Some(home) if home.is_absolute() => home.join(rest),
            _ => bail!("cannot expand ~ in {}: $HOME is not set", path.display()),
        },
        Err(_) => path.to_owned(),
    };
    ensure!(
        path.is_absolute(),
        "{} must be absolute or start with ~/",
        path.display()
    );
    Ok(path)
}

/// Reads and parses a config file; `None` when it does not exist.
fn read(path: &Path) -> Result<Option<ConfigFile>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("reading config file {}", path.display()));
        }
    };
    let (text, migrated) = crate::migrate::config_file(path, text)?;
    let mut file: ConfigFile =
        toml::from_str(&text).with_context(|| format!("invalid config file {}", path.display()))?;
    file.migrated = migrated;
    Ok(Some(file))
}

/// An XDG base directory: `$var` when set to an absolute path, else `$HOME/<fallback>`.
fn xdg_dir(env: &impl Fn(&str) -> Option<OsString>, var: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(dir) = env(var).map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        return Ok(dir);
    }
    match env("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
    {
        Some(home) => Ok(home.join(fallback)),
        None => bail!("cannot locate ${var}: neither it nor $HOME is set to an absolute path"),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| {
            vars.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| OsString::from(v))
        }
    }

    fn write(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("daemon.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn using_the_hubs_accounts_removes_them_and_points_projects_at_the_hub_logins() {
        let home = tempfile::tempdir().unwrap();
        let path = write(
            home.path(),
            "[[accounts]]\nid = \"claude-main\"\nprovider = \"claude\"\n\n\
             [[accounts]]\nid = \"codex-main\"\nprovider = \"codex\"\n\n\
             [[project]]\npaths = [\"/a\"]\ndefault_account = \"claude-main\"\n\n\
             [[project]]\npaths = [\"/b\"]\ndefault_account = \"codex-main\"\n",
        );
        let replaced = BTreeMap::from([(
            AccountId::new("claude-main"),
            AccountId::new("vault-claude-ada"),
        )]);
        let projects = use_hub_accounts(&path, &replaced).unwrap();
        let defaults: Vec<_> = projects
            .entries
            .iter()
            .map(|entry| entry.default_account.clone())
            .collect();
        assert_eq!(
            defaults,
            [
                Some(AccountId::new("vault-claude-ada")),
                Some(AccountId::new("codex-main"))
            ]
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("\"claude-main\""), "{text}");
        let config = Config::load_file(&path).unwrap();
        assert_eq!(
            config.accounts.keys().collect::<Vec<_>>(),
            [&AccountId::new("codex-main")]
        );
    }

    #[test]
    fn a_host_takes_hub_work_in_full_access_unless_its_hub_work_table_says_otherwise() {
        let home = tempfile::tempdir().unwrap();
        let path = write(home.path(), "");
        assert_eq!(
            Config::load_file(&path).unwrap().hub_work,
            HubWorkConfig {
                max_permission: PermissionMode::FullAccess,
                always_on: false,
            }
        );
        let path = write(
            home.path(),
            "[hub_work]\nmax_permission = \"auto_edit\"\nalways_on = true\n",
        );
        assert_eq!(
            Config::load_file(&path).unwrap().hub_work,
            HubWorkConfig {
                max_permission: PermissionMode::AutoEdit,
                always_on: true,
            }
        );
        let path = write(home.path(), "[hub_work]\nmax_permission = \"root\"\n");
        assert!(Config::load_file(&path).is_err());
        // Which machines take work is the hub's now, not the host's.
        let path = write(home.path(), "[hub_work]\nrun = false\n");
        assert!(Config::load_file(&path).is_err());
    }

    #[test]
    fn hub_work_is_written_to_its_own_table_keeping_the_rest_of_the_file() {
        let home = tempfile::tempdir().unwrap();
        let path = write(home.path(), "# mine\n[log]\nlevel = \"debug\"\n");
        let off = HubWorkConfig {
            max_permission: PermissionMode::Ask,
            always_on: true,
        };
        set_hub_work(&path, off).unwrap();
        let config = Config::load_file(&path).unwrap();
        assert_eq!(config.hub_work, off);
        assert_eq!(config.settings().log.level, "debug");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine\n"), "{text}");
        set_hub_work(&path, HubWorkConfig::default()).unwrap();
        assert_eq!(
            Config::load_file(&path).unwrap().hub_work,
            HubWorkConfig::default()
        );
    }

    #[test]
    fn missing_default_file_gives_defaults() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().to_str().unwrap();
        let config = Config::load_with_env(None, env(&[("HOME", home)])).unwrap();
        assert_eq!(config.listen, ["0.0.0.0:7447".parse().unwrap()]);
        assert_eq!(config.data_dir, Path::new(home).join(".local/share/herder"));
        assert_eq!(config.log, LogConfig::default());
        assert_eq!(config.log.format, LogFormat::Pretty);
    }

    #[test]
    fn xdg_dirs_are_honoured() {
        let tmp = tempfile::tempdir().unwrap();
        let config_home = tmp.path().join("cfg");
        std::fs::create_dir_all(config_home.join("herder")).unwrap();
        std::fs::write(
            config_home.join("herder/daemon.toml"),
            "listen = \"127.0.0.1:9000\"\n",
        )
        .unwrap();
        let config = Config::load_with_env(
            None,
            env(&[
                ("HOME", "/nonexistent"),
                ("XDG_CONFIG_HOME", config_home.to_str().unwrap()),
                ("XDG_DATA_HOME", "/srv/data"),
            ]),
        )
        .unwrap();
        assert_eq!(config.listen, ["127.0.0.1:9000".parse().unwrap()]);
        assert_eq!(config.data_dir, Path::new("/srv/data/herder"));
        assert_eq!(config.profile_dir, Some(config_home.join("herder")));
    }

    #[test]
    fn listen_takes_a_list_of_addresses() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            "listen = [\"127.0.0.1:7447\", \"100.124.135.114:7447\", \"[::1]:7447\"]\n",
        );
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        let expected: Vec<SocketAddr> = ["127.0.0.1:7447", "100.124.135.114:7447", "[::1]:7447"]
            .iter()
            .map(|addr| addr.parse().unwrap())
            .collect();
        assert_eq!(config.listen, expected);
    }

    #[test]
    fn listen_rejects_an_empty_list_duplicates_and_non_addresses() {
        let tmp = tempfile::tempdir().unwrap();
        for (text, error) in [
            ("listen = []\n", "`listen` names no address"),
            (
                "listen = [\"127.0.0.1:7447\", \"127.0.0.1:7447\"]\n",
                "`listen` names 127.0.0.1:7447 twice",
            ),
            ("listen = \"localhost\"\n", "or a list of them"),
        ] {
            let path = write(tmp.path(), text);
            let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
            assert!(format!("{err:#}").contains(error), "{text}: {err:#}");
        }
    }

    #[test]
    fn public_addresses_are_normalized_as_clients_save_them() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            "public_addresses = [\"home.example.net\", \"203.0.113.7:443\", \
             \"https://Box.example.com/\", \"wss://box.example.com/herder\", \"[2001:db8::1]\"]\n",
        );
        let config = Config::load_file(&path).unwrap();
        assert_eq!(
            config.public_addresses,
            [
                "home.example.net:7447",
                "203.0.113.7:443",
                "wss://box.example.com",
                "wss://box.example.com/herder",
                "[2001:db8::1]:7447",
            ]
        );
        assert_eq!(config.settings().public_addresses, config.public_addresses);
        let path = write(tmp.path(), "");
        assert!(
            Config::load_file(&path)
                .unwrap()
                .public_addresses
                .is_empty()
        );
    }

    #[test]
    fn public_addresses_refuse_loopback_duplicates_and_what_is_no_address() {
        let tmp = tempfile::tempdir().unwrap();
        for (addresses, why) in [
            ("\"127.0.0.1:7447\"", "this machine itself"),
            ("\"localhost\"", "this machine itself"),
            ("\"wss://[::1]:8443\"", "this machine itself"),
            (
                "\"box.example.com\", \"box.example.com:7447\"",
                "named twice",
            ),
            ("\"ftp://box.example.com\"", "wss:// or https://"),
            ("\"wss://me:pw@box.example.com\"", "user name or password"),
            ("\"box.example.com:0\"", "no valid port"),
            ("\"box example\"", "not a host:port"),
            ("\"\"", "not a host:port"),
        ] {
            let path = write(tmp.path(), &format!("public_addresses = [{addresses}]\n"));
            let err = format!("{:#}", Config::load_file(&path).unwrap_err());
            assert!(
                err.contains("public_addresses") && err.contains(why),
                "{addresses}: {err}"
            );
        }
    }

    #[test]
    fn public_addresses_are_set_and_cleared_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        std::fs::write(&path, "listen = \"0.0.0.0:7447\"\n").unwrap();
        let old = Config::load_file(&path).unwrap().settings();
        let mut new = old.clone();
        new.public_addresses = vec!["wss://box.example.com".into(), "203.0.113.7:7447".into()];
        let config = set_settings(&path, &old, &new).unwrap();
        assert_eq!(config.public_addresses, new.public_addresses);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "listen = \"0.0.0.0:7447\"\n\
             public_addresses = [\"wss://box.example.com\", \"203.0.113.7:7447\"]\n"
        );
        set_settings(&path, &new, &old).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "listen = \"0.0.0.0:7447\"\n"
        );
    }

    #[test]
    fn tunnel_is_a_loopback_address_listen_does_not_name() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            "listen = \"127.0.0.1:7447\"\ntunnel = \"127.0.0.1:7448\"\n",
        );
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.tunnel, Some("127.0.0.1:7448".parse().unwrap()));
        let path = write(tmp.path(), "tunnel = \"[::1]:7448\"\n");
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.tunnel, Some("[::1]:7448".parse().unwrap()));
        let config = Config::load_with_env(None, env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.tunnel, None);

        for (text, error) in [
            ("tunnel = \"0.0.0.0:7448\"\n", "must be a loopback address"),
            (
                "tunnel = \"192.168.1.5:7448\"\n",
                "must be a loopback address",
            ),
            (
                "listen = \"127.0.0.1:7447\"\ntunnel = \"127.0.0.1:7447\"\n",
                "both name 127.0.0.1:7447",
            ),
        ] {
            let path = write(tmp.path(), text);
            let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
            assert!(format!("{err:#}").contains(error), "{text}: {err:#}");
        }

        // A hub's cloudflared is another pod in a cluster, so its tunnel may be any address.
        let path = write(tmp.path(), "mode = \"hub\"\ntunnel = \"0.0.0.0:7448\"\n");
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.tunnel, Some("0.0.0.0:7448".parse().unwrap()));
    }

    #[test]
    fn relative_xdg_dirs_are_ignored() {
        let config =
            Config::load_with_env(None, env(&[("HOME", "/h"), ("XDG_DATA_HOME", "rel")])).unwrap();
        assert_eq!(config.data_dir, Path::new("/h/.local/share/herder"));
    }

    #[test]
    fn the_projects_dir_is_projects_in_the_home_dir_by_default() {
        let config = Config::load_with_env(None, env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.projects.dir, Path::new("/h/Projects"));
        assert_eq!(config.settings().projects.dir, "/h/Projects");
    }

    #[test]
    fn file_overrides_every_field() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            r#"
            listen = "[::1]:8000"
            data_dir = "/var/lib/herder"
            profile_dir = "/etc/herder-profile"

            [log]
            level = "debug"
            format = "json"

            [failover]
            pin = true
            [follow_ups]
            pr_events = false
            stall_after_secs = 900
            max_stall_nudges = 3
            [resources]
            memory_max_percent = 25
            memory_high_percent = 90
            cpu_weight = 200
            child_cpu_weight = 20
            nice = 5
            max_turns = 2
            min_memory_available_mib = 1024
            max_memory_pressure = 30
            max_load_percent = 200
            [projects]
            dir = "/srv/src"
            "#,
        );
        let config = Config::load_with_env(Some(&path), env(&[])).unwrap();
        assert_eq!(
            config,
            Config {
                path: path.clone(),
                listen: vec!["[::1]:8000".parse().unwrap()],
                tunnel: None,
                public_addresses: Vec::new(),
                data_dir: PathBuf::from("/var/lib/herder"),
                profile_dir: Some(PathBuf::from("/etc/herder-profile")),
                log: LogConfig {
                    level: "debug".to_owned(),
                    format: LogFormat::Json,
                },
                migrated: Vec::new(),
                accounts: Accounts::new(),
                binaries: HashMap::new(),
                clis: HashMap::new(),
                failover: FailoverConfig { pin: true },
                titles: TitlesConfig::default(),
                follow_ups: FollowUpsConfig {
                    pr_events: false,
                    stall_after_secs: 900,
                    max_stall_nudges: 3,
                },
                resources: ResourcesConfig {
                    memory_max_percent: 25,
                    memory_high_percent: 90,
                    cpu_weight: 200,
                    child_cpu_weight: 20,
                    nice: 5,
                    max_turns: Some(2),
                    min_memory_available_mib: 1024,
                    max_memory_pressure: 30,
                    max_load_percent: 200,
                },
                projects: ProjectsConfig {
                    dir: PathBuf::from("/srv/src"),
                    ..ProjectsConfig::default()
                },
                mode: Mode::Host,
                hub: None,
                hub_work: HubWorkConfig::default(),
                retention: Retention::default(),
                cliproxyapi: None,
                cliproxyapi_endpoint: None,
                hub_web: None,
                hub_web_settings: None,
                mcp_servers: Vec::new(),
                bots: Vec::new(),
                self_update: None,
                telemetry: Default::default(),
            }
        );
    }

    #[test]
    fn the_hub_table_is_set_and_removed_keeping_the_rest_of_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        let original = "# my daemon\nlisten = \"127.0.0.1:7447\"  # loopback only\n\n\
                        [log]\nlevel = \"debug\"\n";
        std::fs::write(&path, original).unwrap();
        let hub = HubConfig::new(
            "hub.lan:7447".into(),
            "ab".repeat(32),
            Some("ABCDE-FGHJK".into()),
        );
        set_hub(&path, Some(&hub)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original), "{text}");
        assert!(!text.contains("ABCDE"), "the code is never kept: {text}");
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).unwrap();
        assert_eq!(
            config.hub,
            Some(HubConfig {
                pairing_code: None,
                ..hub.clone()
            })
        );

        // Setting it again replaces it; removing it gives the file back as it was.
        let moved = HubConfig {
            address: "10.0.0.9:7447".into(),
            ..hub
        };
        set_hub(&path, Some(&moved)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("[hub]").count(), 1, "{text}");
        assert!(text.contains("10.0.0.9:7447"), "{text}");
        set_hub(&path, None).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // A host with no config file gets one.
        let fresh = tmp.path().join("new/daemon.toml");
        set_hub(&fresh, Some(&moved)).unwrap();
        let config = Config::load_with_env(Some(&fresh), env(&[("HOME", "/home/dev")])).unwrap();
        assert_eq!(config.hub.unwrap().address, "10.0.0.9:7447");
    }

    #[test]
    fn a_host_reaches_its_hub_at_a_tunnel_url_and_may_take_no_relayed_connections() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        let table = |rest: &str| {
            let text = format!("[hub]\nfingerprint = \"{}\"\n{rest}", "ab".repeat(32));
            std::fs::write(&path, text).unwrap();
            Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")]))
                .map(|config| config.hub.unwrap())
        };
        // A tunnel's hostname is usually copied as a web address.
        for (written, read) in [
            ("hub.lan:7447", "hub.lan:7447"),
            ("wss://hub.example.com", "wss://hub.example.com"),
            ("https://Hub.example.com/", "wss://hub.example.com"),
            ("http://127.0.0.1:7448", "ws://127.0.0.1:7448"),
        ] {
            let hub = table(&format!("address = \"{written}\"\n")).unwrap();
            assert_eq!(hub.address, read);
            assert!(hub.relay, "relayed unless turned off");
        }
        let err = table("address = \"ftp://hub.example.com\"\n").unwrap_err();
        assert!(format!("{err:#}").contains("wss:// or https://"), "{err:#}");

        // Turned off, it stays off when the table is written back.
        let hub = table("address = \"wss://hub.example.com\"\nrelay = false\n").unwrap();
        assert!(!hub.relay);
        set_hub(&path, Some(&hub)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("relay = false"), "{text}");
        let again = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).unwrap();
        assert_eq!(again.hub.unwrap(), hub);
        // A hub replicates nowhere, so it has no such switch.
        std::fs::write(&path, "mode = \"hub\"\n[hub]\nrelay = false\n").unwrap();
        assert!(Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).is_err());
    }

    #[test]
    fn the_hub_switches_round_trip_through_the_config_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        let load = || {
            let config = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")]));
            config.unwrap().hub.unwrap()
        };
        let hub = HubConfig::new("hub.lan:7447".into(), "ab".repeat(32), None);
        set_hub(&path, Some(&hub)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("backup = true\nsecrets = true\n"), "{text}");
        assert_eq!((load().backup, load().secrets), (true, true));

        // Each switch changes alone, keeping the rest of the table as written.
        let text = text.replace("[hub]\n", "[hub]\nattachments = true # images too\n");
        std::fs::write(&path, &text).unwrap();
        set_hub_switches(&path, false, true).unwrap();
        assert_eq!((load().backup, load().secrets), (false, true));
        set_hub_switches(&path, true, false).unwrap();
        assert_eq!((load().backup, load().secrets), (true, false));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("attachments = true # images too"), "{text}");
        assert!(load().attachments);

        // Both are on unless the table says otherwise.
        let fingerprint = "ab".repeat(32);
        std::fs::write(
            &path,
            format!("[hub]\naddress = \"hub:7447\"\nfingerprint = \"{fingerprint}\"\n"),
        )
        .unwrap();
        assert_eq!((load().backup, load().secrets), (true, true));

        // A host with no hub has no switches to set.
        set_hub(&path, None).unwrap();
        assert!(set_hub_switches(&path, true, true).is_err());
    }

    #[test]
    fn hub_mode_and_a_hosts_hub_table() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        std::fs::write(&path, "mode = \"hub\"\n").unwrap();
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).unwrap();
        assert_eq!((config.mode, config.hub), (Mode::Hub, None));

        let fingerprint = "AB".repeat(32);
        std::fs::write(
            &path,
            format!(
                "[hub]\naddress = \"hub:7447\"\nfingerprint = \"{fingerprint}\"\n\
                 pairing_code = \"ABCDE-FGHJK\"\n"
            ),
        )
        .unwrap();
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).unwrap();
        assert_eq!(config.mode, Mode::Host);
        assert_eq!(
            config.hub,
            Some(HubConfig::new(
                "hub:7447".into(),
                "ab".repeat(32),
                Some("ABCDE-FGHJK".into())
            ))
        );
        // Images are not backed up unless the host says so.
        assert_eq!(config.hub.unwrap().images_cap(), None);

        std::fs::write(
            &path,
            "[hub]\naddress = \"hub:7447\"\nfingerprint = \"abc\"\n",
        )
        .unwrap();
        let err = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).unwrap_err();
        assert!(format!("{err:#}").contains("hub.fingerprint"), "{err:#}");

        std::fs::write(
            &path,
            format!("mode = \"hub\"\n[hub]\naddress = \"v:1\"\nfingerprint = \"{fingerprint}\"\n"),
        )
        .unwrap();
        assert!(Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).is_err());
    }

    #[test]
    fn images_and_retention_in_the_hub_table() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        let load = |text: String| {
            std::fs::write(&path, text).unwrap();
            Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")]))
        };
        let host = format!(
            "[hub]\naddress = \"hub:7447\"\nfingerprint = \"{}\"\n",
            "ab".repeat(32)
        );
        let hub = load(format!("{host}attachments = true\n"))
            .unwrap()
            .hub
            .unwrap();
        assert_eq!(hub.images_cap(), Some(DEFAULT_ATTACHMENTS_CAP));
        let hub = load(format!(
            "{host}attachments = true\nattachments_cap = 5000\n"
        ))
        .unwrap()
        .hub
        .unwrap();
        assert_eq!(hub.images_cap(), Some(5000));
        let hub = load(format!("{host}attachments_cap = 5000\n"))
            .unwrap()
            .hub
            .unwrap();
        assert_eq!(hub.images_cap(), None);
        let err = load(format!("{host}archive_retention_days = 3\n")).unwrap_err();
        assert!(format!("{err:#}").contains("on the hub"), "{err:#}");

        // Written back as set, and only what differs from the defaults.
        let both = HubConfig {
            attachments: true,
            attachments_cap: 5000,
            ..hub.clone()
        };
        set_hub(&path, Some(&both)).unwrap();
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/home/dev")])).unwrap();
        assert_eq!(config.hub, Some(both));
        let plain = HubConfig::new(hub.address.clone(), hub.fingerprint.clone(), None);
        set_hub(&path, Some(&plain)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("attachments"), "{text}");

        let config = load("mode = \"hub\"\n".into()).unwrap();
        assert_eq!(config.retention.archive_days, 90);
        let config = load("mode = \"hub\"\n[hub]\narchive_retention_days = 30\n".into());
        assert_eq!(config.unwrap().retention.archive_days, 30);
        let config =
            load("mode = \"hub\"\n[hub]\ncliproxyapi = \"http://127.0.0.1:8317\"\n".into());
        assert_eq!(
            config.unwrap().cliproxyapi.as_deref(),
            Some("http://127.0.0.1:8317")
        );
        assert!(load("mode = \"hub\"\n[hub]\ncliproxyapi = \"cpa\"\n".into()).is_err());
        let proxy = "mode = \"hub\"\n[hub]\ncliproxyapi = \"http://127.0.0.1:8317\"\n";
        let config = load(format!(
            "{proxy}cliproxyapi_endpoint = \"https://cpa.lan:8317\"\n"
        ));
        assert_eq!(
            config.unwrap().cliproxyapi_endpoint.as_deref(),
            Some("https://cpa.lan:8317")
        );
        assert!(load(format!("{proxy}cliproxyapi_endpoint = \"cpa.lan\"\n")).is_err());
        let alone = "mode = \"hub\"\n[hub]\ncliproxyapi_endpoint = \"https://cpa.lan:8317\"\n";
        assert!(load(alone.into()).is_err());
        let err = load(format!("{host}cliproxyapi = \"http://127.0.0.1:8317\"\n")).unwrap_err();
        assert!(
            format!("{err:#}").contains("on the hub, not on a host"),
            "{err:#}"
        );
        assert!(load("mode = \"hub\"\n[hub]\narchive_retention_days = 0\n".into()).is_err());
        assert!(load("mode = \"hub\"\n[hub]\nattachments = true\n".into()).is_err());
    }

    #[test]
    fn partial_log_table_keeps_other_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(tmp.path(), "[log]\nformat = \"json\"\n");
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.log.level, "info");
        assert_eq!(config.log.format, LogFormat::Json);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        for text in [
            "port = 1\n",
            "[log]\ncolour = true\n",
            "[tls]\n",
            "[tasks]\n",
            "[follow_ups]\nnudges = 2\n",
        ] {
            let path = write(tmp.path(), text);
            let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
            assert!(
                format!("{err:#}").contains("unknown field"),
                "{text}: {err:#}"
            );
        }
    }

    #[test]
    fn a_missing_file_shows_the_default_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = Config::load_file(&tmp.path().join("daemon.toml"))
            .unwrap()
            .settings();
        assert_eq!(settings.listen, ["0.0.0.0:7447"]);
        assert_eq!(settings.log.format, herder_protocol::LogFormat::Pretty);
        assert!(settings.titles.enabled);
        assert_eq!(settings.resources.max_turns, None);
        assert_eq!(settings.resources.nice, 10);
        assert_eq!(settings.projects.setup_timeout_secs, 600);
        assert_eq!(settings.backup.attachments_cap, DEFAULT_ATTACHMENTS_CAP);
        assert_eq!(settings.backup.archive_retention_days, 90);
        assert!(settings.follow_ups.pr_events);
        assert_eq!(settings.follow_ups.stall_after_secs, 0);
        assert_eq!(settings.follow_ups.max_stall_nudges, 2);
        assert_eq!(settings.telemetry, TelemetrySettings::default());
        assert!(!settings.telemetry.enabled);
    }

    #[test]
    fn the_telemetry_table_turns_diagnostics_on_and_names_a_dsn() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            "[telemetry]\nenabled = true\ndsn = \"https://k@o1.ingest.de.sentry.io/2\"\n",
        );
        let settings = Config::load_file(&path).unwrap().settings();
        assert_eq!(
            settings.telemetry,
            TelemetrySettings {
                enabled: true,
                dsn: Some("https://k@o1.ingest.de.sentry.io/2".into()),
            }
        );
        let path = write(tmp.path(), "[telemetry]\nendpoint = \"x\"\n");
        let err = Config::load_file(&path).unwrap_err();
        assert!(format!("{err:#}").contains("unknown field"), "{err:#}");
    }

    #[test]
    fn turning_telemetry_on_and_off_writes_its_table() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        std::fs::write(&path, "").unwrap();
        let off = Config::load_file(&path).unwrap().settings();
        let mut on = off.clone();
        on.telemetry.enabled = true;
        let config = set_settings(&path, &off, &on).unwrap();
        assert_eq!(config.settings(), on);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[telemetry]\nenabled = true\n"
        );
        let config = set_settings(&path, &on, &off).unwrap();
        assert_eq!(config.settings(), off);
    }

    #[test]
    fn settings_write_only_the_keys_that_changed_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        let kept = "# my daemon\nlisten = \"127.0.0.1:7777\" # loopback only\n\n\
                    [resources]\nnice = 5\nmax_turns = 2 # two at most\n\n\
                    [failover]\npin = true\n";
        std::fs::write(&path, kept).unwrap();
        let old = Config::load_file(&path).unwrap().settings();
        let mut new = old.clone();
        new.listen = vec!["127.0.0.1:7448".into()];
        new.resources.max_turns = Some(6);
        new.titles.model = Some("haiku".into());
        new.follow_ups.stall_after_secs = 600;
        new.binaries.push(ProviderBinary {
            provider: Provider::Claude,
            binary: "/opt/claude/bin/claude".into(),
        });
        let config = set_settings(&path, &old, &new).unwrap();
        assert_eq!(config.settings(), new);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# my daemon\nlisten = \"127.0.0.1:7448\" # loopback only\n\n\
             [resources]\nnice = 5\nmax_turns = 6 # two at most\n\n\
             [failover]\npin = true\n\n\
             [providers.claude]\nbinary = \"/opt/claude/bin/claude\"\n\n\
             [titles]\nmodel = \"haiku\"\n\n\
             [follow_ups]\nstall_after_secs = 600\n"
        );

        // Unchanged settings write nothing.
        let text = std::fs::read_to_string(&path).unwrap();
        set_settings(&path, &new, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_cleared_setting_leaves_the_file_and_an_emptied_table_with_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        std::fs::write(
            &path,
            "[resources]\nmax_turns = 2\n\n[providers.claude]\nbinary = \"/opt/claude\"\n",
        )
        .unwrap();
        let old = Config::load_file(&path).unwrap().settings();
        let mut new = old.clone();
        new.resources.max_turns = None;
        new.binaries.clear();
        set_settings(&path, &old, &new).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn settings_the_daemon_would_not_load_change_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        std::fs::write(&path, "# mine\n").unwrap();
        let old = Config::load_file(&path).unwrap().settings();
        let mut cases = Vec::new();
        let mut new = old.clone();
        new.resources.nice = 30;
        cases.push((new, "resources.nice"));
        let mut new = old.clone();
        new.titles.account = Some(AccountId::new("nobody"));
        cases.push((new, "titles.account"));
        let mut new = old.clone();
        new.backup.archive_retention_days = 30;
        cases.push((new, "archive_retention_days"));
        for (new, key) in cases {
            let err = set_settings(&path, &old, &new).unwrap_err();
            assert!(format!("{err:#}").contains(key), "{key}: {err:#}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "# mine\n");
        }
    }

    #[test]
    fn out_of_range_resources_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        for (text, key) in [
            ("memory_max_percent = 0", "memory_max_percent"),
            ("memory_high_percent = 101", "memory_high_percent"),
            ("child_cpu_weight = 0", "child_cpu_weight"),
            ("nice = 20", "nice"),
            ("max_turns = 0", "max_turns"),
            ("max_turns = 65", "max_turns"),
            ("max_memory_pressure = 0", "max_memory_pressure"),
            ("max_load_percent = 0", "max_load_percent"),
        ] {
            let path = write(tmp.path(), &format!("[resources]\n{text}\n"));
            let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
            assert!(format!("{err:#}").contains(key), "{text}: {err:#}");
        }
    }

    #[test]
    fn unknown_log_format_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(tmp.path(), "[log]\nformat = \"xml\"\n");
        assert!(Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).is_err());
    }

    #[test]
    fn missing_explicit_file_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let err =
            Config::load_with_env(Some(&tmp.path().join("nope.toml")), env(&[("HOME", "/h")]))
                .unwrap_err();
        assert!(err.to_string().contains("not found"), "{err:#}");
    }

    /// Loads `text` as the config file with `$HOME` at `home`; the error text on failure.
    fn load(home: &Path, text: &str) -> Result<Config, String> {
        let path = write(home, text);
        Config::load_with_env(Some(&path), env(&[("HOME", home.to_str().unwrap())]))
            .map_err(|err| format!("{err:#}"))
    }

    #[test]
    fn accounts_are_loaded_with_defaults_and_home_expanded() {
        let home = tempfile::tempdir().unwrap();
        let config = load(
            home.path(),
            r#"
            [[accounts]]
            id = "claude-main"
            provider = "claude"
            label = "Main"

            [[accounts]]
            id = "claude-work"
            provider = "claude"
            config_dir = "~/.claude-work"

            [[accounts]]
            id = "codex"
            provider = "codex"
            config_dir = "/srv/codex"
            "#,
        )
        .unwrap();
        assert_eq!(
            config.accounts,
            Accounts::from([
                (
                    AccountId::new("claude-main"),
                    AccountConfig {
                        provider: Provider::Claude,
                        label: "Main".into(),
                        config_dir: None,
                        fallback: false,
                        endpoint: None,
                    }
                ),
                (
                    AccountId::new("claude-work"),
                    AccountConfig {
                        provider: Provider::Claude,
                        label: "claude-work".into(),
                        config_dir: Some(home.path().join(".claude-work")),
                        fallback: false,
                        endpoint: None,
                    }
                ),
                (
                    AccountId::new("codex"),
                    AccountConfig {
                        provider: Provider::Codex,
                        label: "codex".into(),
                        config_dir: Some(PathBuf::from("/srv/codex")),
                        fallback: false,
                        endpoint: None,
                    }
                ),
            ])
        );
        assert!(config.binaries.is_empty());
    }

    #[test]
    fn provider_binaries_are_bare_names_or_resolved_paths() {
        let home = tempfile::tempdir().unwrap();
        let config = load(
            home.path(),
            r#"
            [providers.claude]
            binary = "~/bin/claude"
            [providers.codex]
            binary = "codex-nightly"
            [providers.opencode]
            binary = "/opt/opencode"
            "#,
        )
        .unwrap();
        assert_eq!(
            config.binaries,
            HashMap::from([
                (Provider::Claude, home.path().join("bin/claude")),
                (Provider::Codex, PathBuf::from("codex-nightly")),
                (Provider::Opencode, PathBuf::from("/opt/opencode")),
            ])
        );
    }

    #[test]
    fn a_compat_cli_runs_under_the_provider_whose_protocol_it_speaks() {
        let home = tempfile::tempdir().unwrap();
        let config = load(
            home.path(),
            r#"
            [providers.claude]
            binary = "~/bin/qodercli"
            compat = "qodercli"
            "#,
        )
        .unwrap();
        assert_eq!(
            config.binaries,
            HashMap::from([(Provider::Claude, home.path().join("bin/qodercli"))])
        );
        assert_eq!(config.clis, HashMap::from([(Provider::Claude, Cli::Qoder)]));

        let error = load(
            home.path(),
            r#"
            [providers.codex]
            binary = "codex"
            compat = "qodercli"
            "#,
        )
        .unwrap_err();
        assert!(error.contains("only claude runs a compat CLI"), "{error}");
    }

    #[test]
    fn titles_are_on_by_default_and_take_a_provider_model_and_account() {
        let tmp = tempfile::tempdir().unwrap();
        let config =
            Config::load_with_env(Some(&write(tmp.path(), "")), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(config.titles, TitlesConfig::default());
        assert!(config.titles.enabled);

        let path = write(
            tmp.path(),
            r#"
            [[accounts]]
            id = "codex-main"
            provider = "codex"
            config_dir = "/codex"

            [titles]
            enabled = false
            provider = "codex"
            model = "gpt-6-luna"
            account = "codex-main"
            "#,
        );
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(
            config.titles,
            TitlesConfig {
                enabled: false,
                provider: Some(Provider::Codex),
                model: Some("gpt-6-luna".to_owned()),
                account: Some(AccountId::new("codex-main")),
            }
        );
    }

    #[test]
    fn mcp_servers_are_loaded_in_order_with_their_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write(
            tmp.path(),
            "[[mcp_servers]]\nname = \"github\"\ncommand = \"~/bin/github-mcp\"\n\
             args = [\"stdio\"]\nenv = { GITHUB_HOST = \"github.com\" }\n\
             secrets = [\"GITHUB_TOKEN\", \"work/JIRA_TOKEN\"]\n\n\
             [[mcp_servers]]\nname = \"linear\"\nurl = \"https://mcp.linear.app/mcp\"\n\
             headers = { Authorization = \"Bearer {secret:linear/API_KEY}\" }\nenabled = false\n\
             project = \"github.com/herder-sh/herder\"\n\n\
             [[mcp_servers]]\nname = \"legacy\"\nurl = \"http://127.0.0.1:9000/sse\"\n\
             transport = \"sse\"\n",
        );
        let config = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap();
        assert_eq!(
            config.settings().mcp_servers,
            [
                McpServerSettings {
                    name: "github".into(),
                    enabled: true,
                    project: None,
                    transport: McpTransport::Stdio {
                        command: "~/bin/github-mcp".into(),
                        args: vec!["stdio".into()],
                        env: HashMap::from([("GITHUB_HOST".into(), "github.com".into())]),
                        secrets: vec![
                            "GITHUB_TOKEN".parse().unwrap(),
                            "work/JIRA_TOKEN".parse().unwrap(),
                        ],
                    },
                },
                McpServerSettings {
                    name: "linear".into(),
                    enabled: false,
                    project: Some(ProjectId::new("github.com/herder-sh/herder")),
                    transport: McpTransport::Http {
                        url: "https://mcp.linear.app/mcp".into(),
                        headers: HashMap::from([(
                            "Authorization".into(),
                            "Bearer {secret:linear/API_KEY}".into()
                        )]),
                    },
                },
                McpServerSettings {
                    name: "legacy".into(),
                    enabled: true,
                    project: None,
                    transport: McpTransport::Sse {
                        url: "http://127.0.0.1:9000/sse".into(),
                        headers: HashMap::new(),
                    },
                },
            ]
        );
    }

    #[test]
    fn invalid_mcp_servers_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        for (entry, expected) in [
            ("name = \"herder\"\ncommand = \"x\"", "not \"herder\""),
            ("name = \"a.b\"\ncommand = \"x\"", "name must be"),
            ("name = \"x\"", "give it a `command` or a `url`"),
            (
                "name = \"x\"\ncommand = \"x\"\nurl = \"https://e.com\"",
                "give it a `command` or a `url`",
            ),
            (
                "name = \"x\"\ncommand = \"x\"\nheaders = { A = \"b\" }",
                "a stdio server takes no `url` or `headers`",
            ),
            (
                "name = \"x\"\nurl = \"https://e.com\"\nsecrets = [\"TOKEN\"]",
                "takes no `command`, `args`, `env` or `secrets`",
            ),
            (
                "name = \"x\"\nurl = \"ftp://e.com\"",
                "is not http or https",
            ),
            ("name = \"x\"\nurl = \"not a url\"", "url \"not a url\""),
            ("name = \"x\"\ntransport = \"sse\"", "needs a `url`"),
            ("name = \"x\"\ncommand = \"bin/x\"", "must be absolute"),
            (
                "name = \"x\"\ncommand = \"x\"\nsecrets = [\"lower\"]",
                "is not a secret name",
            ),
            (
                "name = \"x\"\nurl = \"https://e.com\"\nheaders = { \"A B\" = \"c\" }",
                "is not a header name",
            ),
            (
                "name = \"x\"\ncommand = \"x\"\ntimeout = 5",
                "unknown field",
            ),
            (
                "name = \"x\"\nurl = \"https://e.com\"\n\
                 headers = { Authorization = \"Bearer {secret:KEY\" }",
                "headers: Authorization: `{secret:` is never closed",
            ),
            (
                "name = \"x\"\nurl = \"https://e.com\"\n\
                 headers = { Authorization = \"Bearer {secret:Linear/KEY}\" }",
                "`Linear/KEY` is not a secret name",
            ),
            (
                "name = \"x\"\ncommand = \"x\"\nenv = { KEY = \"{secret:KEY}\" }",
                "name the secret in `secrets` instead",
            ),
        ] {
            let path = write(tmp.path(), &format!("[[mcp_servers]]\n{entry}\n"));
            let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{entry}: {err:#}");
        }
        let twice = "[[mcp_servers]]\nname = \"x\"\ncommand = \"x\"\n\
                     [[mcp_servers]]\nname = \"x\"\nurl = \"https://e.com\"\n";
        let path = write(tmp.path(), twice);
        let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
        assert!(format!("{err:#}").contains("named \"x\""), "{err:#}");
    }

    #[test]
    fn mcp_servers_are_added_changed_toggled_and_removed_from_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        let kept = "[[mcp_servers]]\nname = \"docs\" # the team's docs\n\
                    url = \"https://docs.example.com/mcp\"\n\n\
                    [[mcp_servers]]\nname = \"old\"\ncommand = \"old-server\"\n";
        std::fs::write(&path, kept).unwrap();
        let old = Config::load_file(&path).unwrap().settings();

        let mut new = old.clone();
        new.mcp_servers.retain(|server| server.name != "old");
        new.mcp_servers.push(McpServerSettings {
            name: "github".into(),
            enabled: false,
            project: Some(ProjectId::new("github.com/herder-sh/herder")),
            transport: McpTransport::Stdio {
                command: "github-mcp-server".into(),
                args: vec!["stdio".into()],
                env: HashMap::from([("B".into(), "2".into()), ("A".into(), "1".into())]),
                secrets: vec!["GITHUB_TOKEN".parse().unwrap()],
            },
        });
        new.mcp_servers.push(McpServerSettings {
            name: "events".into(),
            enabled: true,
            project: None,
            transport: McpTransport::Sse {
                url: "https://events.example.com/sse".into(),
                headers: HashMap::from([("Authorization".into(), "Bearer t".into())]),
            },
        });
        let config = set_settings(&path, &old, &new).unwrap();
        assert_eq!(config.settings(), new);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[[mcp_servers]]\nname = \"docs\" # the team's docs\n\
             url = \"https://docs.example.com/mcp\"\n\n\
             [[mcp_servers]]\nname = \"github\"\nenabled = false\n\
             project = \"github.com/herder-sh/herder\"\ncommand = \"github-mcp-server\"\n\
             args = [\"stdio\"]\nenv = { A = \"1\", B = \"2\" }\nsecrets = [\"GITHUB_TOKEN\"]\n\n\
             [[mcp_servers]]\nname = \"events\"\nurl = \"https://events.example.com/sse\"\n\
             transport = \"sse\"\nheaders = { Authorization = \"Bearer t\" }\n"
        );

        // Turned on, and the rest removed.
        let mut on = new.clone();
        on.mcp_servers.retain(|server| server.name == "github");
        on.mcp_servers[0].enabled = true;
        let config = set_settings(&path, &new, &on).unwrap();
        assert_eq!(config.settings(), on);
        let mut none = on.clone();
        none.mcp_servers.clear();
        set_settings(&path, &on, &none).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn an_invalid_mcp_server_from_a_client_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("daemon.toml");
        std::fs::write(&path, "# mine\n").unwrap();
        let old = Config::load_file(&path).unwrap().settings();
        let server = |name: &str| McpServerSettings {
            name: name.into(),
            enabled: true,
            project: None,
            transport: McpTransport::Http {
                url: "https://e.com/mcp".into(),
                headers: HashMap::new(),
            },
        };
        for servers in [vec![server("herder")], vec![server("x"), server("x")]] {
            let mut new = old.clone();
            new.mcp_servers = servers;
            assert!(set_settings(&path, &old, &new).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "# mine\n");
        }
    }

    #[test]
    fn invalid_titles_are_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let accounts = "[[accounts]]\nid = \"main\"\nprovider = \"claude\"\n\
                        [[accounts]]\nid = \"grok\"\nprovider = \"grok\"\n";
        for (titles, expected) in [
            ("provider = \"grok\"", "with claude or codex, not grok"),
            ("account = \"nobody\"", "nobody is not an account"),
            ("account = \"grok\"", "grok is a grok account"),
            (
                "provider = \"codex\"\naccount = \"main\"",
                "main is not a codex account",
            ),
            ("model = \" \"", "titles.model is empty"),
            ("color = \"red\"", "unknown field"),
        ] {
            let path = write(tmp.path(), &format!("{accounts}[titles]\n{titles}\n"));
            let err = Config::load_with_env(Some(&path), env(&[("HOME", "/h")])).unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{titles}: {err:#}");
        }
    }

    #[test]
    fn invalid_accounts_are_rejected() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("file"), "").unwrap();
        let account = |fields: &[&str]| format!("[[accounts]]\n{}\n", fields.join("\n"));
        let claude = |id: &str, extra: &str| {
            account(&[&format!("id = {id:?}"), "provider = \"claude\"", extra])
        };
        let cases = [
            (
                claude("a", "") + &account(&["id = \"a\"", "provider = \"codex\""]),
                "account id a is used twice",
            ),
            (
                account(&["id = \"a\"", "provider = \"gemini\""]),
                "herder cannot run gemini sessions",
            ),
            (
                account(&["id = \"a\"", "provider = \"nope\""]),
                "herder cannot run nope sessions",
            ),
            (claude("a b", ""), "must be letters"),
            (claude("", ""), "must be letters"),
            (
                claude("a", "config_dir = \"rel/dir\""),
                "must be absolute or start with ~/",
            ),
            (
                claude("a", "config_dir = \"~/.claude\""),
                "omit config_dir to use it",
            ),
            (claude("a", "config_dir = \"~/file\""), "is not a directory"),
            (
                claude("a", "") + &claude("b", ""),
                "another claude account already uses the default location",
            ),
            (
                claude("a", "config_dir = \"/x\"") + &claude("b", "config_dir = \"/x/\""),
                "another claude account already uses /x",
            ),
            (account(&["id = \"a\""]), "missing field `provider`"),
            (claude("a", "token = \"x\""), "unknown field `token`"),
            // Every account takes part in rotation: there is nothing to opt in to, only out.
            (claude("a", "failover = true"), "unknown field `failover`"),
            (claude("a", "fallback = \"yes\""), "invalid type"),
            (
                "[providers.nope]\nbinary = \"x\"\n".to_owned(),
                "herder cannot run nope",
            ),
            ("[providers.claude]\n".to_owned(), "missing field `binary`"),
            // Failover stays on the session's provider: there is nothing to fall back to.
            (
                "[failover]\nproviders = [\"codex\"]\n".to_owned(),
                "unknown field `providers`",
            ),
        ];
        for (text, expected) in cases {
            let err = load(home.path(), &text).unwrap_err();
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn accounts_of_different_providers_may_both_use_the_default_location() {
        let home = tempfile::tempdir().unwrap();
        let config = load(
            home.path(),
            "[[accounts]]\nid = \"a\"\nprovider = \"claude\"\n\
             [[accounts]]\nid = \"b\"\nprovider = \"codex\"\n",
        )
        .unwrap();
        assert_eq!(config.accounts.len(), 2);
    }

    #[test]
    fn projects_are_loaded_with_remotes_normalised_and_home_expanded() {
        let home = tempfile::tempdir().unwrap();
        let config = load(
            home.path(),
            r##"
            [[accounts]]
            id = "claude-main"
            provider = "claude"

            [projects]
            dir = "/srv/src/"
            setup_timeout_secs = 90
            exclude = ["~/Projects/old/"]

            [[project]]
            name = "herder"
            remotes = ["git@github.com:herder-sh/herder.git", "https://gitlab.com/mirror/herder/"]
            paths = ["~/old/herder"]
            default_account = "claude-main"
            default_permission_mode = "auto_edit"
            setup_command = "make bootstrap"
            icon = "design/mark.svg"
            icon_background = "#FFFFFF"

            [[project]]
            paths = ["/srv/scratch"]
            "##,
        )
        .unwrap();
        assert_eq!(
            config.projects,
            ProjectsConfig {
                dir: PathBuf::from("/srv/src"),
                setup_timeout: std::time::Duration::from_secs(90),
                exclude: vec![home.path().join("Projects/old")],
                entries: vec![
                    ProjectEntry {
                        name: Some("herder".to_owned()),
                        remotes: vec![
                            ProjectId::new("github.com/herder-sh/herder"),
                            ProjectId::new("gitlab.com/mirror/herder"),
                        ],
                        paths: vec![home.path().join("old/herder")],
                        default_account: Some(AccountId::new("claude-main")),
                        default_permission_mode: Some(PermissionMode::AutoEdit),
                        setup_command: Some("make bootstrap".to_owned()),
                        icon: Some(PathBuf::from("design/mark.svg")),
                        icon_background: Some("#FFFFFF".to_owned()),
                        private_artifacts: false,
                    },
                    ProjectEntry {
                        paths: vec![PathBuf::from("/srv/scratch")],
                        ..ProjectEntry::default()
                    },
                ],
            }
        );
    }

    #[test]
    fn invalid_projects_are_rejected() {
        let home = tempfile::tempdir().unwrap();
        let cases = [
            (
                "[[project]]\nname = \"x\"\n",
                "project \"x\": needs remotes or paths",
            ),
            (
                "[[project]]\nremotes = [\"/local/path\"]\n",
                "is not a remote URL",
            ),
            (
                "[[project]]\nremotes = [\"git@github.com:o/r.git\"]\n\
                 [[project]]\nremotes = [\"https://github.com/o/r\"]\n",
                "project entry 2: remote github.com/o/r is in another entry too",
            ),
            (
                "[[project]]\npaths = [\"/a\"]\n[[project]]\npaths = [\"/a/\"]\n",
                "path /a is in another entry too",
            ),
            (
                "[[project]]\npaths = [\"rel\"]\n",
                "must be absolute or start with ~/",
            ),
            (
                "[[project]]\npaths = [\"/a\"]\ndefault_account = \"nope\"\n",
                "default_account nope is not an account",
            ),
            (
                "[[project]]\npaths = [\"/a\"]\nicon = \"/etc/logo.png\"\n",
                "icon must be relative to the project's clone",
            ),
            (
                "[[project]]\npaths = [\"/a\"]\nicon_background = \"white\"\n",
                "icon_background \"white\" is not a #rrggbb colour",
            ),
            (
                "[[project]]\npaths = [\"/a\"]\nicon_background = \"#fff\"\n",
                "is not a #rrggbb colour",
            ),
            ("[projects]\ndir = \"rel\"\n", "projects.dir"),
            ("[projects]\ndepth = 2\n", "unknown field `depth`"),
            (
                "[projects]\nsetup_timeout_secs = 0\n",
                "projects.setup_timeout_secs must be at least 1",
            ),
            (
                "[[project]]\npaths = [\"/a\"]\nid = \"x\"\n",
                "unknown field `id`",
            ),
        ];
        for (text, expected) in cases {
            let err = load(home.path(), text).unwrap_err();
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn projects_are_added_and_set_keeping_the_rest_of_the_file() {
        let home = tempfile::tempdir().unwrap();
        let original = "# my daemon\n[[accounts]]\nid = \"main\" # the default login\n\
                        provider = \"claude\"\n\n[[project]]\nname = \"herder\" # renamed\n\
                        remotes = [\"git@github.com:herder-sh/herder.git\"]\n";
        let path = write(home.path(), original);

        let projects = add_project(&path, None, Path::new("/src/app")).unwrap();
        assert_eq!(projects.entries.len(), 2);
        assert_eq!(projects.entries[1].paths, [PathBuf::from("/src/app")]);
        let projects = add_project(&path, Some(0), Path::new("/src/herder")).unwrap();
        assert_eq!(projects.entries[0].paths, [PathBuf::from("/src/herder")]);

        let settings = ProjectSettings {
            name: Some("The app".into()),
            default_permission_mode: Some(PermissionMode::FullAccess),
            default_account: Some(AccountId::new("main")),
            setup_command: Some("make \"setup\"".into()),
            icon_background: Some("#1a1a1a".into()),
            private_artifacts: false,
        };
        set_project_settings(&path, Some(1), Path::new("/src/app"), &settings).unwrap();
        let projects = set_project_settings(&path, None, Path::new("/src/new"), &settings).unwrap();
        for entry in &projects.entries[1..] {
            assert_eq!(
                (
                    entry.name.as_deref(),
                    entry.default_permission_mode,
                    entry.default_account.clone(),
                    entry.setup_command.as_deref(),
                    entry.icon_background.as_deref()
                ),
                (
                    Some("The app"),
                    Some(PermissionMode::FullAccess),
                    Some(AccountId::new("main")),
                    Some("make \"setup\""),
                    Some("#1a1a1a")
                )
            );
        }
        assert_eq!(projects.entries[2].paths, [PathBuf::from("/src/new")]);
        // Absent settings are cleared.
        let projects =
            set_project_settings(&path, Some(1), Path::new("/src/app"), &Default::default())
                .unwrap();
        assert_eq!(
            (
                &projects.entries[1].name,
                projects.entries[1].default_permission_mode,
                &projects.entries[1].default_account,
                &projects.entries[1].setup_command,
                &projects.entries[1].icon_background
            ),
            (&None, None, &None, &None, &None)
        );

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with(
                "# my daemon\n[[accounts]]\nid = \"main\" # the default login\n\
                 provider = \"claude\"\n\n[[project]]\nname = \"herder\" # renamed\n"
            ),
            "{text}"
        );
        let home = home.path().to_str().unwrap();
        let config = Config::load_with_env(Some(&path), env(&[("HOME", home)])).unwrap();
        // The default projects dir is in the test's own home, read_projects' in the real one.
        assert_eq!(config.projects.entries, projects.entries);
        assert_eq!(read_projects(&path).unwrap(), projects);
    }

    #[test]
    fn a_project_edit_that_does_not_fit_leaves_the_file_alone() {
        let home = tempfile::tempdir().unwrap();
        let original = "[[project]]\npaths = [\"/src/app\"]\n";
        let path = write(home.path(), original);
        let err = add_project(&path, None, Path::new("/src/app")).unwrap_err();
        assert!(format!("{err:#}").contains("in another entry"), "{err:#}");
        let settings = ProjectSettings {
            default_account: Some(AccountId::new("nobody")),
            ..ProjectSettings::default()
        };
        let err =
            set_project_settings(&path, Some(0), Path::new("/src/app"), &settings).unwrap_err();
        assert!(format!("{err:#}").contains("is not an account"), "{err:#}");
        assert!(set_project_settings(&path, Some(3), Path::new("/x"), &settings).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // A missing file is created.
        let path = home.path().join("new/daemon.toml");
        let projects = add_project(&path, None, Path::new("/src/app")).unwrap();
        assert_eq!(projects.entries[0].paths, [PathBuf::from("/src/app")]);
        assert_eq!(read_projects(&path).unwrap(), projects);
    }

    #[test]
    fn a_removed_project_leaves_the_entries_and_is_excluded() {
        let home = tempfile::tempdir().unwrap();
        let original = "# mine\n[[project]]\nname = \"herder\"\n\
                        remotes = [\"git@github.com:herder-sh/herder.git\"]\n\
                        paths = [\"/src/herder\", \"/src/fork\"]\n\n\
                        [[project]]\npaths = [\"/src/app/\"]\n";
        let path = write(home.path(), original);
        let projects = remove_project(
            &path,
            &[PathBuf::from("/src/app"), PathBuf::from("/src/herder")],
        )
        .unwrap();
        // The entry with remotes keeps its name; the one left empty goes.
        assert_eq!(
            projects.entries,
            [ProjectEntry {
                name: Some("herder".into()),
                remotes: vec![ProjectId::new("github.com/herder-sh/herder")],
                paths: vec![PathBuf::from("/src/fork")],
                ..ProjectEntry::default()
            }]
        );
        assert_eq!(
            projects.exclude,
            [PathBuf::from("/src/app"), PathBuf::from("/src/herder")]
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("# mine\n")
        );
        // Removing again excludes nothing twice; adding takes it out of the list.
        let projects = remove_project(&path, &[PathBuf::from("/src/app")]).unwrap();
        assert_eq!(projects.exclude.len(), 2);
        let projects = add_project(&path, None, Path::new("/src/app")).unwrap();
        assert_eq!(projects.exclude, [PathBuf::from("/src/herder")]);
        assert_eq!(projects.entries[1].paths, [PathBuf::from("/src/app")]);
        assert_eq!(read_projects(&path).unwrap(), projects);
    }

    fn settings<'a>(
        label: &'a str,
        config_dir: Option<&'a str>,
        fallback: Option<bool>,
    ) -> AccountSettings<'a> {
        AccountSettings {
            label,
            config_dir,
            fallback,
            endpoint: None,
            key: None,
            key_secret: None,
        }
    }

    fn added(provider: Provider, dir: &Path) -> AccountConfig {
        AccountConfig {
            provider,
            label: "Work \"2\"".into(),
            config_dir: Some(dir.to_owned()),
            fallback: false,
            endpoint: None,
        }
    }

    #[test]
    fn an_added_account_is_appended_keeping_the_rest_of_the_file() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let env = || env(&vars);
        let original = "# my daemon\nlisten = \"127.0.0.1:9000\"\n\n[[accounts]]\nid = \"main\"\n\
                        provider = \"claude\" # the default login\n\n[providers.codex]\nbinary = \"codex\"";
        let path = write(home.path(), original);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let dir = home.path().join(".claude-work");
        let account = added(Provider::Claude, &dir);
        append_account_with_env(&path, &AccountId::new("work"), &account, env()).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original), "{text}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        let config = Config::load_with_env(Some(&path), env()).unwrap();
        assert_eq!(config.accounts[&AccountId::new("work")], account);
        assert_eq!(config.accounts.len(), 2);
        assert_eq!(config.listen, ["127.0.0.1:9000".parse().unwrap()]);
        assert_eq!(config.binaries[&Provider::Codex], PathBuf::from("codex"));
    }

    #[test]
    fn adding_an_account_creates_a_missing_file() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let env = || env(&vars);
        let path = home.path().join("herder/daemon.toml");
        let account = added(Provider::Codex, &home.path().join(".codex-2"));
        append_account_with_env(&path, &AccountId::new("codex-2"), &account, env()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let config = Config::load_with_env(Some(&path), env()).unwrap();
        assert_eq!(config.accounts[&AccountId::new("codex-2")], account);
        assert_eq!(config.path, path);
    }

    #[test]
    fn an_account_that_does_not_fit_leaves_the_file_alone() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let env = || env(&vars);
        let original = "[[accounts]]\nid = \"a\"\nprovider = \"codex\"\nconfig_dir = \"/x\"\n";
        let path = write(home.path(), original);
        let cases = [
            ("a", added(Provider::Codex, Path::new("/y")), "used twice"),
            (
                "b",
                added(Provider::Codex, Path::new("/x")),
                "already uses /x",
            ),
        ];
        for (id, account, expected) in cases {
            let err =
                append_account_with_env(&path, &AccountId::new(id), &account, env()).unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{id}: {err:#}");
        }
        // An inline accounts array cannot be followed by a table of it.
        let inline = write(home.path(), "accounts = []\n");
        let account = added(Provider::Codex, Path::new("/z"));
        assert!(append_account_with_env(&inline, &AccountId::new("c"), &account, env()).is_err());
        assert_eq!(std::fs::read_to_string(&inline).unwrap(), "accounts = []\n");
        assert_eq!(
            std::fs::read_dir(home.path()).unwrap().count(),
            1,
            "no temporary file is left behind"
        );
    }
    #[test]
    fn account_settings_preserve_config_and_reject_unsafe_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.toml");
        let original = "# keep this comment\n[[accounts]]\nid = 'work'\nprovider = 'codex'\nlabel = 'Old'\n\n[[accounts]]\nid = 'other'\nprovider = 'codex'\nconfig_dir = '/tmp/herder-other'\n";
        std::fs::write(&path, original).unwrap();
        let id = AccountId::new("work");
        let previous = AccountConfig {
            provider: Provider::Codex,
            label: "Old".into(),
            config_dir: None,
            fallback: false,
            endpoint: None,
        };
        let renamed = set_account_settings(
            &path,
            &id,
            &previous,
            &settings(" Work ", None, None),
            false,
        )
        .unwrap();
        assert_eq!(renamed.label, "Work");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with("# keep this comment")
        );
        let saved = std::fs::read_to_string(&path).unwrap();
        // Under this test's temp dir, so a leftover `/tmp/herder-new` file cannot
        // make `allowed = true` fail with "is not a directory".
        let new_dir = dir.path().join("herder-new");
        let new = new_dir.to_str().unwrap();
        for (id, label, directory, allowed) in [
            ("work", "", None, true),
            ("missing", "Work", None, true),
            ("work", "Work", Some("relative"), true),
            ("work", "Work", Some("/tmp/herder-other"), true),
            ("work", "Work", Some(new), false),
        ] {
            assert!(
                set_account_settings(
                    &path,
                    &AccountId::new(id),
                    &renamed,
                    &settings(label, directory, Some(true)),
                    allowed
                )
                .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        }
        let updated = set_account_settings(
            &path,
            &id,
            &renamed,
            &settings("Work", Some(new), None),
            true,
        )
        .unwrap();
        assert_eq!(updated.config_dir, Some(new_dir));
        let loaded: ConfigFile = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            resolve_accounts(loaded.accounts, &|key| std::env::var_os(key)).unwrap()[&id],
            updated
        );
    }

    fn fleet(url: &str) -> Endpoint {
        Endpoint {
            url: url.into(),
            key: EndpointKey::Held(SecretValue::new("cpa-client-key").unwrap()),
        }
    }

    #[test]
    fn an_endpoint_account_round_trips_with_a_config_dir_of_its_own() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let env = || env(&vars);
        let path = home.path().join("daemon.toml");
        let account = AccountConfig {
            provider: Provider::Claude,
            label: "Fleet".into(),
            config_dir: Some(home.path().join(".claude-fleet")),
            fallback: false,
            endpoint: Some(fleet("http://127.0.0.1:8317")),
        };
        append_account_with_env(&path, &AccountId::new("fleet"), &account, env()).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("endpoint = \"http://127.0.0.1:8317\"\nkey = \"cpa-client-key\"\n"),
            "{text}"
        );
        assert!(!text.contains("config_dir"), "{text}");
        let config = Config::load_with_env(Some(&path), env()).unwrap();
        assert_eq!(config.accounts[&AccountId::new("fleet")], account);
        assert!(
            !format!("{:?}", config.accounts).contains("cpa-client-key"),
            "the key never shows in a log"
        );
    }

    #[test]
    fn a_codex_account_can_have_an_endpoint_too() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let path = write(
            home.path(),
            "[[accounts]]\nid = \"fleet\"\nprovider = \"codex\"\n\
             endpoint = \"http://127.0.0.1:8317\"\nkey = \"cpa-client-key\"\n",
        );
        let config = Config::load_with_env(Some(&path), env(&vars)).unwrap();
        let account = &config.accounts[&AccountId::new("fleet")];
        assert_eq!(account.provider, Provider::Codex);
        assert_eq!(account.endpoint, Some(fleet("http://127.0.0.1:8317")));
        assert_eq!(account.config_dir, Some(home.path().join(".codex-fleet")));
    }

    #[test]
    fn an_endpoint_accounts_key_can_be_a_hub_secret_and_switches_back_and_forth() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let path = write(
            home.path(),
            "[[accounts]]\nid = \"hub\"\nprovider = \"claude\"\n\
             endpoint = \"https://hub.example.com:8317\"\nkey_secret = \"CLIPROXYAPI_KEY\"\n",
        );
        let config = Config::load_with_env(Some(&path), env(&vars)).unwrap();
        let account = &config.accounts[&AccountId::new("hub")];
        let secret: SecretRef = "CLIPROXYAPI_KEY".parse().unwrap();
        assert_eq!(
            account.endpoint.as_ref().unwrap().key,
            EndpointKey::Secret(secret.clone())
        );
        // Written back as the secret's name; the file holds no key.
        let added = home.path().join("added.toml");
        append_account_with_env(&added, &AccountId::new("hub"), account, env(&vars)).unwrap();
        let text = std::fs::read_to_string(&added).unwrap();
        assert!(
            text.contains("key_secret = \"CLIPROXYAPI_KEY\"\n"),
            "{text}"
        );
        assert!(!text.contains("\nkey = "), "{text}");

        // A held key takes the secret's place, and the other way round.
        let key = SecretValue::new("typed-key").unwrap();
        let held = set_account_settings(
            &path,
            &AccountId::new("hub"),
            account,
            &AccountSettings {
                key: Some(&key),
                ..settings("Hub", None, None)
            },
            true,
        )
        .unwrap();
        assert_eq!(held.endpoint.as_ref().unwrap().key, EndpointKey::Held(key));
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("key_secret")
        );
        let again = set_account_settings(
            &path,
            &AccountId::new("hub"),
            &held,
            &AccountSettings {
                key_secret: Some(&secret),
                ..settings("Hub", None, None)
            },
            true,
        )
        .unwrap();
        assert_eq!(again.endpoint.unwrap().key, EndpointKey::Secret(secret));
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("typed-key")
        );

        for (entry, error) in [
            (
                "endpoint = \"http://cpa\"\nkey = \"k\"\nkey_secret = \"K\"",
                "not both",
            ),
            (
                "endpoint = \"http://cpa\"\nkey_secret = \"not a name\"",
                "key_secret",
            ),
            ("key_secret = \"K\"", "needs its endpoint"),
        ] {
            let path = write(
                home.path(),
                &format!("[[accounts]]\nid = \"v\"\nprovider = \"claude\"\n{entry}\n"),
            );
            let err = Config::load_with_env(Some(&path), env(&vars)).unwrap_err();
            assert!(format!("{err:#}").contains(error), "{entry}: {err:#}");
        }
    }

    #[test]
    fn an_endpoint_account_needs_a_url_a_key_claude_and_no_config_dir() {
        let home = tempfile::tempdir().unwrap();
        let vars = [("HOME", home.path().to_str().unwrap())];
        let entry = |extra: &str| format!("[[accounts]]\nid = \"fleet\"\n{extra}\n");
        let cases = [
            (
                "provider = \"claude\"\nendpoint = \"ftp://cpa\"\nkey = \"k\"",
                "not an http or https URL",
            ),
            (
                "provider = \"claude\"\nendpoint = \"not a url\"\nkey = \"k\"",
                "is not a URL",
            ),
            (
                "provider = \"claude\"\nendpoint = \"http://cpa\"",
                "needs its client key",
            ),
            (
                "provider = \"claude\"\nendpoint = \"http://cpa\"\nkey = \"\"",
                "key must not be empty",
            ),
            ("provider = \"claude\"\nkey = \"k\"", "needs its endpoint"),
            (
                "provider = \"cursor\"\nendpoint = \"http://cpa\"\nkey = \"k\"",
                "only claude and codex accounts",
            ),
            (
                "provider = \"claude\"\nendpoint = \"http://cpa\"\nkey = \"k\"\n\
                 config_dir = \"/srv/fleet\"",
                "omit config_dir",
            ),
        ];
        for (extra, expected) in cases {
            let path = write(home.path(), &entry(extra));
            let err = Config::load_with_env(Some(&path), env(&vars)).unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{extra}: {err:#}");
        }
        // Its dir is where a login account of its id would be added, so the two conflict.
        let path = write(
            home.path(),
            &format!(
                "{}{}",
                entry("provider = \"claude\"\nendpoint = \"http://cpa\"\nkey = \"k\""),
                "[[accounts]]\nid = \"login\"\nprovider = \"claude\"\nconfig_dir = \"~/.claude-fleet\"\n"
            ),
        );
        let err = Config::load_with_env(Some(&path), env(&vars)).unwrap_err();
        assert!(format!("{err:#}").contains("already uses"), "{err:#}");
    }

    #[test]
    fn an_endpoint_accounts_endpoint_and_key_change_and_a_login_accounts_cannot() {
        // The daemon's own environment, as set_account_settings resolves with it.
        let home = tempfile::tempdir().unwrap();
        let path = write(
            home.path(),
            "[[accounts]]\nid = \"fleet\"\nprovider = \"claude\"\nendpoint = \"http://a:1\"\n\
             key = \"old\"\n\n[[accounts]]\nid = \"main\"\nprovider = \"claude\"\n",
        );
        let load = |id: &str| {
            Config::load_with_env(Some(&path), |key| std::env::var_os(key))
                .unwrap()
                .accounts[&AccountId::new(id)]
                .clone()
        };
        let (fleet_id, main_id) = (AccountId::new("fleet"), AccountId::new("main"));
        let previous = load("fleet");
        let key = SecretValue::new("new-key").unwrap();
        let change = AccountSettings {
            endpoint: Some("https://cpa.example:8317"),
            key: Some(&key),
            ..settings("Fleet", None, None)
        };
        let updated = set_account_settings(&path, &fleet_id, &previous, &change, false).unwrap();
        assert_eq!(
            updated.endpoint,
            Some(Endpoint {
                url: "https://cpa.example:8317".into(),
                key: EndpointKey::Held(key.clone())
            })
        );
        assert_eq!(updated.config_dir, previous.config_dir);
        assert_eq!(load("fleet"), updated);
        // Absent keeps them.
        let renamed = set_account_settings(
            &path,
            &fleet_id,
            &updated,
            &settings("Renamed", None, None),
            false,
        )
        .unwrap();
        assert_eq!(renamed.endpoint, updated.endpoint);

        let saved = std::fs::read_to_string(&path).unwrap();
        let refused = [
            (
                &fleet_id,
                settings("Fleet", Some("/srv/fleet"), None),
                "herder's own",
            ),
            (
                &main_id,
                AccountSettings {
                    endpoint: Some("http://b:1"),
                    ..settings("Main", None, None)
                },
                "no endpoint",
            ),
            (
                &main_id,
                AccountSettings {
                    key: Some(&key),
                    ..settings("Main", None, None)
                },
                "no endpoint",
            ),
            (
                &fleet_id,
                AccountSettings {
                    endpoint: Some("ftp://b"),
                    ..settings("Fleet", None, None)
                },
                "http or https",
            ),
        ];
        for (id, change, expected) in refused {
            let previous = load(id.as_str());
            let err = set_account_settings(&path, id, &previous, &change, true).unwrap_err();
            assert!(format!("{err:#}").contains(expected), "{err:#}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        }
    }

    #[test]
    fn an_account_is_made_fallback_only_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.toml");
        std::fs::write(&path, "[[accounts]]\nid = 'work'\nprovider = 'codex'\n").unwrap();
        let id = AccountId::new("work");
        let load = || {
            let file: ConfigFile =
                toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            resolve_accounts(file.accounts, &|key| std::env::var_os(key)).unwrap()[&id].clone()
        };
        let rotating = load();
        assert!(!rotating.fallback, "an account rotates by default");
        let fallback = set_account_settings(
            &path,
            &id,
            &rotating,
            &settings("Work", None, Some(true)),
            false,
        )
        .unwrap();
        assert!(fallback.fallback);
        assert_eq!(load(), fallback);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("fallback = true")
        );
        // Leaving it out keeps it.
        let renamed = set_account_settings(
            &path,
            &id,
            &fallback,
            &settings("Renamed", None, None),
            false,
        )
        .unwrap();
        assert!(renamed.fallback);
        let back = set_account_settings(
            &path,
            &id,
            &renamed,
            &settings("Renamed", None, Some(false)),
            false,
        )
        .unwrap();
        assert!(!back.fallback);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("fallback"));
        assert_eq!(load(), back);
    }

    #[test]
    fn hub_web_storage_defaults_to_disk_kept_forever_or_names_a_bucket() {
        let load = |extra: &str| {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("daemon.toml");
            std::fs::write(
                &path,
                format!(
                    "mode = 'hub'\n[hub.web]\nenabled = true\nlisten = '127.0.0.1:0'\n\
                     public_url = 'https://web.example.com'\n{extra}"
                ),
            )
            .unwrap();
            Config::load_file(&path).map(|config| config.hub_web.unwrap())
        };
        let web = load("").unwrap();
        assert_eq!(web.storage, ArtifactStorage::Disk);
        assert_eq!(web.retention_days, None);
        let web = load("retention_days = 30\n[hub.web.storage]\nkind = 'disk'").unwrap();
        assert_eq!(web.storage, ArtifactStorage::Disk);
        assert_eq!(web.retention_days, Some(30));

        let web = load(
            "[hub.web.storage]\nkind = 's3'\nbucket = 'herder'\n\
             endpoint = 'https://account.r2.cloudflarestorage.com'\nregion = 'auto'",
        )
        .unwrap();
        assert_eq!(
            web.storage,
            ArtifactStorage::S3(S3Storage {
                bucket: "herder".into(),
                endpoint: Some(
                    url::Url::parse("https://account.r2.cloudflarestorage.com").unwrap()
                ),
                region: Some("auto".into()),
                path_style: true,
            })
        );
        let web =
            load("[hub.web.storage]\nkind = 's3'\nbucket = 'herder'\npath_style = false").unwrap();
        assert!(matches!(
            web.storage,
            ArtifactStorage::S3(S3Storage {
                endpoint: None,
                region: None,
                path_style: false,
                ..
            })
        ));

        for (extra, error) in [
            ("retention_days = 0", "retention_days"),
            ("[hub.web.storage]\nkind = 's3'", "bucket"),
            (
                "[hub.web.storage]\nkind = 'disk'\nbucket = 'herder'",
                "takes no bucket",
            ),
            ("[hub.web.storage]\nkind = 'gcs'", "unknown variant"),
            (
                "[hub.web.storage]\nkind = 's3'\nbucket = 'b'\nendpoint = 'ftp://example.com'",
                "endpoint",
            ),
            (
                "[hub.web.storage]\nkind = 's3'\nbucket = 'b'\nendpoint = 'https://key:secret@example.com'",
                "endpoint",
            ),
            (
                "[hub.web.storage]\nkind = 's3'\nbucket = 'b'\nsecret_access_key = 'x'",
                "unknown field",
            ),
        ] {
            let err = format!("{:#}", load(extra).unwrap_err());
            assert!(err.contains(error), "{extra}: {err}");
        }
    }
}
