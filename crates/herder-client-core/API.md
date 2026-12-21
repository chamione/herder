# herder-client-core public API

`CLIENT_API_VERSION = 36`

This is the reviewed reference for the API the TUI, the `herder` CLI and the native apps
(SwiftUI, GTK4, Compose) build on. The rustdoc of each item is the detailed contract; this file
says what exists, why, and how it maps to foreign languages.

## Stability

- The surface is every public item reachable from the crate root. `public-api.txt` lists it
  (signatures, fields, variants, derives; no docs or bodies), and the `public_api` test fails
  when the code and the list differ.
- A change that can break a client (anything removed, renamed, or changed in its fields,
  variants, derives or signature) bumps `CLIENT_API_VERSION` by one. Additions keep it. The
  test refuses to rewrite the list for a breaking change unless the version went up.
- To change the API on purpose: change the code, update this file, bump the version if it
  breaks, then run
  `UPDATE_PUBLIC_API=1 cargo test -p herder-client-core --test public_api` and commit
  `public-api.txt`. Such a change is a `[CONTRACT]` todo of its own (AGENTS.md).
- The API passes `herder-protocol` types through (`HostId`, `SessionHead`, `Event`,
  `CommandBody`, ...). Those are versioned by `PROTOCOL_VERSION` and change only in a
  protocol `[CONTRACT]` todo; this list names them but does not track their fields. Protocol
  version 4 (P0.10) changed them without changing this API: `Account.failover` is gone,
  `CreateSession` takes a `provider` and an optional `permission_mode`, and there are new
  commands and results for images, folders, projects and unarchiving. P0.12 added the
  `RemoveProject` command, a compatible addition that keeps both versions. P0.14 added
  `Project.icon` and the `GetProjectIcon` command, compatible too. P0.13 added, also
  compatibly, the `ForkSession` command with its `SessionForked` result, and a
  hub's `HubStatus` message (`HubStatus`, `HostReplication`). P0.20 added, compatibly,
  `SessionHead.queue` (`QueuedPrompt`, `PromptId`) and the `RemoveQueued`, `MoveQueued` and
  `SendQueuedNow` commands. The `SetResourceLimits` command, with `MAX_TURNS_LIMIT`, was
  added compatibly too. Handing a session off between machines added, compatibly, the
  `UploadHistory` command (`HistoryPart`) and `ForkSession`'s `relay` (`Relay`), and so were the `GetSettings`, `SetSettings` and
  `RestartDaemon` commands with their `Settings` result (`DaemonSettings`). Uploading a
  project's icon added, compatibly, the `SetProjectIcon` command and `Project.icon_uploaded`. The `MergeQueued`
  command was added compatibly too. P11.5 added, compatibly, the skill library: the
  `SetSkillsRepo`, `PutSkill` (`SkillFile`), `DeleteSkill`, `ImportSkill`, `PullSkills` and
  `SetSkillEnabled` commands, and the `SkillsStatus` (`LibrarySkill`, `ProviderReload`,
  `SkillReload`) and `SessionSkills` (`SessionSkill`, `SkillSource`) messages. P11.1 added,
  compatibly, `TurnCompleted.usage` (`TurnUsage`) and the `GetUsageSummary` command with its
  `UsageSummary` result (`UsagePeriod`, `UsageTotal`). `Project.icon_background` and the `icon_background` of
  `SetProjectSettings` were added compatibly too, as was its `name` (absent, blank or the last
  segment of the id goes back to that segment). P12.1 added, compatibly, `Item.follow_up`
  (`FollowUp`, `FollowUpReason`), `PullRequest.head_sha` and `unresolved_threads`, and
  `DaemonSettings.follow_ups` (`FollowUpSettings`).
  `SkillsStatus.accounts` (`AccountSkills`) and `SkillSource::Account`, the skills in each
  account's own config dir, were added compatibly, as was writing to a skill library with no
  repository, the machine's own.
  P11.11 added, compatibly, files of any type on a prompt: `SendPrompt.files` (`PromptFile`),
  `Attachment.name`, `QueuedPrompt.files` and `HistoryPart::File`, with `FILE_MEDIA_TYPE`,
  `MAX_FILE_BYTES` and `MAX_FILE_NAME_BYTES`; `MAX_PROMPT_IMAGE_BYTES` became
  `MAX_PROMPT_ATTACHMENT_BYTES`, covering a prompt's images and files together.
  Publishing artifacts added, compatibly, `EventBody::ArtifactPublished`, whose attachment
  `get_attachment` fetches like a prompt's file, `EventBody::attachments`, and
  `Project.private_artifacts` with the `private_artifacts` of `SetProjectSettings`.
  MCP servers added, compatibly, `DaemonSettings.mcp_servers` (`McpServerSettings`,
  `McpTransport`, `SecretRef`). P26.1 added, compatibly, `DaemonSettings.public_addresses`,
  which daemons name in `ServerHello.addresses`, invites and claim links; the client follows
  them without an API change (see Daemon settings).
  P26.14 added, compatibly, the `GetLatestEvents` command with its `LatestEvents` result
  (`LATEST_EVENTS`, `LATEST_EVENTS_BYTES`): a session's latest events, answered ahead of the
  replays queued for the connection, which an app shows while a long session replays.
  P27.1 added, compatibly, the remote access commands (`GetRemoteAccess`, `SetRemoteAccess`,
  `EnrollWireGuard`, `UnenrollWireGuard`, `GetRelayToken`) with their results (`RemoteAccess`,
  `WireGuardEnrolled`, `RelayToken`) and types (`RemoteAccessSettings`, `WireGuardSettings`,
  `CloudflareSettings`, `WireGuardOffer`, `RouteStatus`, `RouteState`, `WireGuardEnrollment`,
  `RelayGrant`); see [Routes](#routes).
  P29.1 added, compatibly, `Command.trace`, the W3C trace context a command runs under, and
  `DaemonSettings.telemetry` (`TelemetrySettings`); this API grew `send_traced`,
  `Diagnostics` and `set_diagnostics` without breaking anything (see Diagnostics).
  P26.20 added, compatibly, the `ShowSessions` command: the sessions a client shows, whose
  replays the daemon takes ahead of the others waiting. Apps do not send it: they call
  `Client::show_sessions`, which sends it on each connection.
  P26.22 added, compatibly, the `GetHubUsage` command with its `HubUsage` result
  (`HubUsageTotal`, `HubFailoverTotal`): what each of a hub's provider logins was used for on
  every host, which a hub adds up from the journals they replicate (see Turn usage).
  P39.2 added `Machine::placements`, version 36 (a new field breaks struct literals): a
  hub's sessions asked for on the best machine (`place_session`), as its `placements` message
  last listed them, which an app follows to show why a request waits and to open the session
  once placed.

## Shape, and how it maps to UniFFI

The API is designed so that the UniFFI layer (P6.2, for Swift and Kotlin) wraps it without
adapting anything:

| Rust                                                          | UniFFI                          |
| ------------------------------------------------------------- | ------------------------------- |
| `Client`, `SessionSubscription`, `TerminalStream`, `Changes`, `PendingSignIn`, `FrontDoorSignIn` | objects (`Arc`, `Send + Sync`)  |
| `Machine`, `ConnectionQuality`, `SessionUpdate`, `NewAccount`, `FleetLink`, `FleetPerson`, `FleetMachine`, `LoginUri`, `OwnUri`, `FrontDoor` | records |
| `ConnectionState`, `TerminalEvent`                            | enums with named fields         |
| `Error`                                                       | error enum with named fields    |
| `async fn` methods                                            | async methods on a tokio runtime (`async_runtime = "tokio"`) |
| protocol newtype ids (`HostId`, `SessionId`, ...)             | custom types over `String`      |
| other protocol types                                          | remote records and enums        |

Rules the surface keeps, and `public_api` checks the object rules:

- Every argument and return value is owned: `String`, `Vec`, `Option`, `HashMap`, primitive
  integers, records, enums. No references beyond `&self`, no generics, no lifetimes, no
  `PathBuf` (`Client::open` takes the config dir as a `String`).
- Objects and every future their methods return are `Send`; objects are `Send + Sync`.
- Streams are pull-based objects with an `async fn next(&self)` that returns `None` (or
  `false`) when it ends. They need no foreign callback interface; Swift wraps one in an
  `AsyncSequence`, Kotlin in a `Flow`. Dropping (in Swift/Kotlin: releasing) the object
  unsubscribes or detaches.
- `Client::open` must be called within a tokio runtime; the FFI layer owns that runtime.
- `FleetLink`, `LoginUri` and `OwnUri` parse with `FromStr` and format with
  `Display`. UniFFI cannot export trait impls on records, so the FFI layer exports them as
  plain functions.
- `Client::log_in` takes a closure and is Rust-only, for `herder login`, the TUI and the
  Linux app; the FFI layer does
  not export it. An app signs in with `Client::sign_in` and approves logins with `send`.
- The one callback is the `Authenticator` an app passes to `Client::open_with_passkey`: the
  platform's passkey API, which only the app can call. The FFI layer exports it as a foreign
  trait, `PasskeyAuthenticator`, with an async `assert`.

The `auth` module is Rust-only plumbing (TLS device keys and certificate pinning) for whatever
else connects to a daemon as a device: the hub's replicator in `herder-daemon`, and tests.
It is part of the frozen list but not of the foreign-language surface.

## Coverage by area

Everything a client does is one of: read the machines list, stream a session, send a command,
stream a terminal. Commands are `herder_protocol::CommandBody` values sent with
`Client::send`, so a new command is a protocol change, not a client-core change. Queries
(`GetAttachment`, `ListDirectory`) are commands too: their answer is the `CommandResult`, and
the daemon does not remember it, so a resend after a reconnect asks again.

| Area      | Read                                                                 | Act                                                                                       |
| --------- | -------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| Machines  | `Client::machines`, `Client::changes`, `Machine::connection`, `quality`, `role`, `user_id`, `person_id`, `address_headers`, `pinned_address`, `disabled_addresses`, `front_doors`; `route_kind`; `Client::wireguard_tunnels` | `Client::sign_in`, `share`, `rename`, `set_addresses`, `set_address_headers`, `begin_front_door_sign_in` (`FrontDoorSignIn::url`, `finish`), `set_route`, `import_wireguard`, `remove_wireguard`, `set_push`, `reconnect`, `forget`, `unforget`, `suspend`, `wake`, `synced`; `FleetLink` |
| Sessions  | `Machine::sessions`, `Client::subscribe_session` → `SessionUpdate`, `Client::show_sessions`; a `UserMessage`'s `attachments`; `SessionHead::queue` | `send`: `CreateSession` (by account, by provider, or the project's default), `ArchiveSession`, `UnarchiveSession`, `SendPrompt` (with `images` and `files`), `GetAttachment` → `CommandResult::Attachment`, `GetLatestEvents` → `CommandResult::LatestEvents`, `Interrupt`, `RemoveQueued`, `MoveQueued`, `SendQueuedNow`, `MergeQueued` (see Prompt queue), `SetModel`, `SetPermissionMode`, `ComposeDown` |
| Projects  | `Machine::projects`; a `Project`'s `remote`, the URL `CloneProject` clones it onto another machine from (none without a remote), `icon`, the hash of its icon, to cache it by, `icon_uploaded`, whether an owner uploaded it, and `icon_background`, the colour behind it | anyone: `send`: `GetProjectIcon` → `CommandResult::ProjectIcon` (`not_found` when it has none; fetch again when `icon` changes). Owners: `send`: `ListDirectory` → `CommandResult::Directory`, `AddProject` → `CommandResult::ProjectAdded`, `CloneProject` (a git URL or GitHub `owner/repo`, into a new folder, or without one into a folder named after the repository in the machine's projects dir; `conflict` when it exists) → `CommandResult::ProjectAdded`, `SetProjectSettings`, `RemoveProject` (refused with `conflict` while it has live sessions; deletes nothing on disk), `SetProjectIcon` (an `Image` of one of `PROJECT_ICON_MEDIA_TYPES`, at most `MAX_PROJECT_ICON_BYTES`, else `bad_request`; `None` goes back to the icon found in the clone) |
| Approvals | `ApprovalRequested` / `QuestionAsked` / `…Escalated` / `…Resolved` / `QuestionAnswered` events; `SessionHead::children_need_you` | `send`: `AnswerApproval`, `AnswerQuestion`                                               |
| Terminals | `Machine::terminals`; `TerminalStream::next` → `TerminalEvent`       | `Client::open_terminal`, `attach_terminal`, `close_terminal` (owners only); `TerminalStream::input`, `resize`; drop = detach |
| PRs       | `PrLinked` / `PrUpdated` / `PrUnlinked` events                       | `send`: `LinkPr`, `UnlinkPr`                                                              |
| Accounts  | `Machine::accounts`, `failover` (the pin; every account takes part in rotation), `Machine::providers` (each runnable CLI on the machine); `AccountSwitched` / `ProviderSwitched` events | `Client::add_account` with `NewAccount` (a login terminal), `install_provider` (an install terminal; owners only), `log_in_account` (a login terminal for an account whose login expired), `close_terminal` (cancels a login: no account, the config dir the machine created removed); `send`: `SwitchAccount`, `SwitchProvider`. `provider_catalog`, `catalog_entry`, `next_account_id` and `provider_hints` are the shared add-account and model lists |
| Skills    | `Machine::skills` (the library as that daemon has it: `repo`, `head`, `last_pull`, `pull_error`, each skill's `name`, `description`, whether `enabled` there and the `providers` it reaches, and per provider when a running session sees a change: `live`, `next_turn` or `next_session`), `Machine::session_skills` (per live session, the library, project and account skills its agent may use, each with its `source`); `SkillsStatus::accounts` lists each account's own skills, for a session not started yet | owners: `send`: `SetSkillsRepo`, `PutSkill`, `DeleteSkill`, `ImportSkill`, `PullSkills`, `SetSkillEnabled` (per machine); members are refused with `forbidden`. A write commits and pushes through the one daemon it is sent to. The client keeps every machine where the user is owner on one library: an accepted `SetSkillsRepo` is sent on to the others, and to any that connects later naming another repository or none (as one paired since); a repository set from another device on a connected machine becomes the library; after an accepted write every other machine gets `PullSkills`, at once or once it reconnects. Each machine's `skills` (`head`, `last_pull`, `pull_error`) shows where it stands |
| Fleet     | `Machine::hosts` (a hub), `Machine::hub` (what it holds of each host, live), `Machine::placements` (a hub's best-machine requests, live; `PlaceSession`, `CancelPlacement`), `SessionHead::host_id`, `Machine::projects`, `resources`, `session_usage` | read-only: a hub rejects commands with `read_only`. To fork any session (its host up or gone) onto a host, call `Client::fork_session` with the machine that lists it and the destination (owners of the destination only) → `CommandResult::SessionForked`; the new session joins the destination's list, the original is left as it is. It forks a session of the destination from its own journal, else relays the history from a connected machine that lists it (its own machine, else a hub the client is signed in to); hosts never read each other's sessions |

## Reference

### Catalog

Shared provider and model names so the TUI and the apps do not drift. These are functions at
the crate root, not methods on `Client`.

- `provider_catalog() -> &'static [CatalogEntry]` — Claude, Codex, Cursor, OpenCode, Grok, in
  that order. Gemini is omitted: herder cannot run its sessions.
- `catalog_entry(provider: &Provider) -> Option<&'static CatalogEntry>` — that row, if named.
- `next_account_id(provider: &Provider, taken) -> String` — `cursor`, then `cursor-2`.
- `provider_hints(machine: &Machine, all: &[Machine]) -> Vec<ProviderHint>` — quiet
  used-elsewhere and update lines for `machine`, inferred from the other machines you own.
  An update line appears only when another machine reports a newer `--version`.

`CatalogEntry` is `provider`, `display_name`, `default_model` (empty is the provider's own
default), `models` (`CatalogModel`: `id`, `name`, `detail`). `ProviderHint` is `provider` and
`kind`: `Missing { on }` or `Update { version, newer }`.

### Constants

- `CLIENT_API_VERSION: u32` — the version of this API.

### Functions

- `route_kind(address: String) -> RouteKind` — what carries a connection to one of a
  machine's addresses, for an app to name the route. See [Routes](#routes).
### Diagnostics

- `set_diagnostics(diagnostics: Option<Diagnostics>)` — turns sharing diagnostics on or off
  for the whole process. See [Diagnostics](#diagnostics).

### `Client` (object)

The client: paired machines and one connection supervisor per machine. Cheap to clone;
everything stops once the last clone is dropped.

| Method | Does |
| ------ | ---- |
| `open(config_dir: String, client: String) -> Result<Client, Error>` | Opens the profile in `config_dir`, starts from its offline cache, and starts connecting to every saved machine. `client` names the client in daemon logs. |
| `open_with_passkey(config_dir: String, client: String, authenticator: Arc<dyn Authenticator>) -> Result<Client, Error>` | `open` for a client that signs passkey assertions, as the apps do with Face ID. See [Passkeys](#passkeys). |
| `open_demo(demo: Demo) -> Client` | Opens a recorded fleet with no profile and no connection; see [Demo](#demo). |
| `machines() -> Vec<Machine>` | Every paired machine, in pairing order. |
| `changes() -> Changes` | Notifications that `machines()` changed. |
| `async share() -> Result<FleetLink, Error>` | The `herder://fleet` link of every saved machine, connected or not, by the name this device gives it, and of the person this device acts for, by their name and passkeys as the connected machines list them (`list_people`), for another device of the person to sign in to each with one of those passkeys. It carries no code, and no loopback address (`localhost`, `127.0.0.0/8`, `::1`): a machine with only those is left out. Fails with `Local` while no machine is left, in a demo, and while no connected machine knows this device as a person; with the machines' error when none lists the person. See [Fleet links](#fleet-links). |
| `rename(host_id: HostId, name: String) -> Result<(), Error>` | Shows a machine as `name` on this device. |
| `set_addresses(host_id: HostId, addresses: Vec<String>) -> Result<(), Error>` | Connects to a machine at `addresses`, in this order of preference, from now on; each a host or IP with an optional port (7447 by default), a tunnel's `wss://` URL, or `hub://<host id>` (see Addresses). Fails with `Error::Local` on an invalid address or an empty list. |
| `set_route(host_id: HostId, address: String, choice: RouteChoice) -> Result<(), Error>` | Pins one of a machine's addresses (the only one dialled), disables it (never dialled, kept so a hello does not add it back), or puts it back in the race (`Auto`). Fails with `Local` for an address the machine does not have, or for disabling its last enabled one. See [Routes](#routes). |
| `import_wireguard(name: String, config: String) -> Result<WireGuardTunnel, Error>` | Imports a WireGuard config (a `.conf` file's text, or its QR code's) as the tunnel `name`, replacing one of the same id, for herder's own connections only; kept in this device's profile, private key included. Fails with `Local`, saying why, for a config herder cannot use. |
| `wireguard_tunnels() -> Result<Vec<WireGuardTunnel>, Error>` | The imported tunnels, in import order, then each hub's this device enrolled with; without their keys. |
| `remove_wireguard(id: String) -> Result<(), Error>` | Removes an imported tunnel and its key. `Local` for an unknown id. |
| `gateway() -> GatewayState` | How connections to other machines leave this device: through the herder daemon that runs on it (`Through { host_id }`), which then opens every socket and holds the imported WireGuard configs, directly where none runs (`Direct`, as on iOS), or directly while that daemon does not answer (`Down { host_id, error }`). `changes()` tells when it changes. See `docs/remote-access.md`, The daemon is the brain. |
| `async set_push(registration: Option<PushRegistration>) -> Result<(), Error>` | Has every hub this device is signed in to push its notifications about sessions to `registration` (`register_push`), or stop with `None` (`unregister_push`): each connected hub at once, any other once it connects, each again on every connection. Kept in memory only: the app sets it on every launch. `Demo` in a demo. |
| `async reconnect(host_id: HostId) -> Result<String, Error>` | Drops a machine's connection, if up, and connects again at once, racing its addresses in order: the address the new connection uses, or `Unreachable` when none answered. |
| `forget(host_id: HostId) -> Result<(), Error>` | Unpairs a machine on this device; a hub's list never adds it back. |
| `unforget(host_id: HostId) -> Result<(), Error>` | Lets a hub's list add a forgotten machine back, once it trusts this device again. |
| `async sign_in(hosts: Vec<String>, fingerprint: String, passkeys: Vec<String>) -> Result<PendingSignIn, Error>` | Connects to a machine under a new device key to sign in as a person: the `PendingSignIn` holds what the person's passkey signs, restricted to the credential ids `passkeys` (a fleet link's person's; empty for any passkey). Fails with `Unreachable` when no address answered. See [Signing in](#signing-in). |
| `async sign_in_shared(machine: FleetMachine, passkeys: Vec<String>) -> Result<PendingSignIn, Error>` | `sign_in` to a machine of a fleet link, also through the routes the link gives it: `hub://` through a hub this device is signed in to by now, the hub's relay, and, for the hub, its sign-in pass. Sign in to the hub first. Signed in to the hub through its pass, the device enrolls its own WireGuard key and gets its own relay token on the same connection before the hub is saved; the pass is never saved. See [Fleet links](#fleet-links). |
| `async log_in(machine: FleetMachine, shown: impl FnOnce(&str, Timestamp) + Send) -> Result<Machine, Error>` | Rust-only, for `herder login`, the TUI and the Linux app: signs this device in to a machine, of a fleet link or built from an address and fingerprint, without a passkey, through the routes `sign_in_shared` takes (the hub's sign-in pass, `hub://`). `shown` gets the code to show, bound to this connection, and when it expires; once an app of a person approves it, the machine is saved as theirs, with this device's own WireGuard key and relay token where it came through a pass. The pass is never saved. Fails with `Rejected` when the request expires or is refused. |
| `async synced(host_id: HostId) -> Result<(), Error>` | Waits until a machine is connected and has sent everything owed for what was sent before. |
| `suspend()` | The app went to the background: saves the offline cache (blocking) and stops retrying lost connections. |
| `wake()` | The app is in the foreground, or its network changed: moves each WireGuard tunnel that is up to the current network, reconnects every disconnected machine now and probes every connected one, replacing a dead connection. |
| `subscribe_session(host_id: HostId, session_id: SessionId) -> Result<SessionSubscription, Error>` | Streams a session, cached state first, across reconnects. |
| `show_sessions(host_id: HostId, session_ids: Vec<SessionId>) -> Result<(), Error>` | Says which sessions of the machine the app shows now, replacing what it said before (empty: none). Their replays go first on each connection; see Flaky networks. |
| `async send(host_id: HostId, command: CommandBody) -> Result<CommandResult, Error>` | Sends a command and waits for the answer; resent with the same id after a reconnect. |
| `async send_traced(host_id: HostId, command: CommandBody, trace: String) -> Result<CommandResult, Error>` | `send` under the app's span: `trace` is its W3C `traceparent`, which goes to the daemon only while the process shares diagnostics. See [Diagnostics](#diagnostics). |
| `async open_terminal(host_id: HostId, session_id: SessionId, cols: u16, rows: u16) -> Result<TerminalStream, Error>` | Opens a shell in a session's worktree; owners only. |
| `async add_account(host_id: HostId, account: NewAccount, cols: u16, rows: u16) -> Result<TerminalStream, Error>` | Runs a provider login in a login terminal; owners only. |
| `async install_provider(host_id: HostId, provider: Provider, cols: u16, rows: u16) -> Result<TerminalStream, Error>` | Installs or updates a provider's CLI in a terminal; owners only. Refused when this OS has no recipe or the caller is a member. |
| `async log_in_account(host_id: HostId, account_id: AccountId, cols: u16, rows: u16) -> Result<TerminalStream, Error>` | Runs the provider login of an existing account again, in its own config dir, in a login terminal; owners only. `bad_request` for an unknown account. |
| `async attach_terminal(host_id: HostId, terminal_id: TerminalId) -> Result<TerminalStream, Error>` | Attaches to an open terminal; owners only, one stream per terminal per client. |
| `async approve_action(host_id: HostId, request_id: String) -> Result<(), Error>` | Approves one of a machine's `approvals` with an assertion the `Authenticator` signs: the device that asked does what it asked, once. `Local` without an authenticator, `not_found` once the request is closed. |
| `async refuse_action(host_id: HostId, request_id: String) -> Result<(), Error>` | Refuses one of a machine's `approvals`; the device that asked is told so. |
| `async close_terminal(host_id: HostId, terminal_id: TerminalId) -> Result<(), Error>` | Closes a terminal, streamed or not, by hanging up its program; every stream of it ends with `TerminalEvent::Closed`. Owners only; `not_found` for a terminal that is not open. Cancels a login: it adds no account, and the config dir the machine created for it is removed. |

### Streams (objects)

- `Changes::next() -> bool` (async) — `true` once the machines changed, coalescing; `false`
  once the client stops.
- `SessionSubscription::next() -> Option<SessionUpdate>` (async) — the next update; `None`
  once the client or the machine stops. Dropping it unsubscribes.
- `TerminalStream` — `next() -> Option<TerminalEvent>` (async), `terminal_id() -> TerminalId`,
  `input(data: Vec<u8>)`, `resize(cols: u16, rows: u16)`. Dropping it detaches; the shell keeps
  running.

### Records

- `Machine` — `host_id`, `name`, `addresses` (in order of preference), `address:
  Option<String>` (the one the current connection uses; `None` while not connected),
  `fingerprint`, `connection`, `quality`, `role`, `person_id` (`Option<PersonId>`: the person
  this device acts for there, from its latest hello; `None` before the first connection), `herder_version` (`Option<String>`: the
  daemon's herder version from its latest hello; `None` before the first connection and from
  daemons before `UpdateDaemon`), `sessions`, `hosts`, `projects`, `accounts`, `failover`, `providers` (`Vec<ProviderStatus>`:
  each runnable provider's CLI on the machine, as last listed; `latest_version` when a newer
  release is out), `terminals`, `resources`,
  `session_usage`, `hub` (`Option<HubStatus>`: a hub's totals and per-host replication;
  `None` for a daemon and while not connected), `skills` (`Option<SkillsStatus>`: the skill
  library as the daemon has it; `None` until it sends it and while not connected),
  `session_skills` (`HashMap<SessionId, Vec<SessionSkill>>`: the skills each live session's
  agent may use; empty while not connected), `update` (`Option<UpdateStage>`: where an
  owner's `UpdateDaemon` stands; `None` until one starts and while not connected),
  `approvals` (`Vec<ApprovalRequest>`: what this person's devices without a passkey ask to
  do there, oldest first; empty while not connected and for a client without an
  `Authenticator`).
- `ConnectionQuality` — `connected_since: Option<Timestamp>` (when the current connection
  was established; `None` while not connected), `reconnects: u32` (connections established
  after the first, since the client opened), `last_rtt_ms`, `average_rtt_ms`, `min_rtt_ms`,
  `max_rtt_ms: Option<u32>` (round trips of the last 20 pongs on the current connection, in
  milliseconds; `None` until one came back), `missed_pongs: u32` (pings whose pong did not come
  back before the next ping was due, late or lost, since the client opened).
- `SessionUpdate` — `events: Vec<Event>` (new durable events, in seq order) and
  `streaming: Vec<Item>` (every item streaming now; replaces the previous list).
- `NewAccount` — `account_id`, `provider`, `label: Option<String>`, `config_dir: Option<String>`.
- `FleetMachine` — one machine of a fleet link: `hosts: Vec<String>`, `fingerprint: String`,
  `name: Option<String>` (its name on the sharing device, to show before signing in),
  `host_id: Option<HostId>` (for a machine reached through a hub or its relay, which name it
  by it) and `pass: Option<SignInPass>` (the hub's sign-in pass, for the hub).
- `FleetPerson` — who shares a fleet link: `name: String`, and `passkeys: Vec<String>`, their
  passkeys' credential ids, base64url, never empty.
- `FleetLink` — `person: FleetPerson` and `machines: Vec<FleetMachine>`, never empty;
  `FromStr` (fails with `Error::InvalidLink`, also for a link with a code or without its
  person) and `Display` (`herder://fleet?…`). See [Fleet links](#fleet-links).
- `LoginUri` — `hosts: Vec<String>`, `fingerprint: String`, `code: String` (`XXX-XXX`):
  the machine a terminal waits on in `herder login` and the code an app approves it with;
  `FromStr` and `Display` (`herder://login?…`).
- `OwnUri` — the same fields and `name: Option<String>`: a fresh machine waiting for its
  first owner, its claim code (case and separators do not matter) and its name to show;
  `FromStr` (skipping parameters it does not know) and `Display` (`herder://own?…`, as
  `herder service install` and `herder claim` print it).
- `Demo` — `machines: Vec<DemoMachine>`; serde, as the apps bundle it. See [Demo](#demo).
- `DemoMachine` — `machine: Machine` (as `machines()` listed it), `logs: Vec<Vec<Event>>`
  (each session's events, in seq order from its first), `answers: Vec<DemoAnswer>`.
- `DemoAnswer` — `command: CommandBody`, `result: CommandResult`: a command that only reads
  and the daemon's answer.
- `Diagnostics` — `install_id: String` (a random id the app made once for this install),
  `sentry_dsn: Option<String>`, `posthog_token: Option<String>` (the write-only client keys
  the app was built with; nothing goes to a service without its key).

### Enums

- `ConnectionState` — `Connecting`, `Connected`, `Disconnected { error: String }`.
- `GatewayState` — `Direct`, `Through { host_id }`, `Down { host_id, error: String }`.
- `TerminalEvent` — `Output { data: Vec<u8> }`, `Reattached`, `Closed { exit_code: Option<i32> }`.
- `Error` — `InvalidLink { message }`, `UnknownMachine { host_id }`,
  `Rejected { info: ErrorInfo }` (the daemon refused; `info.code` says why, e.g. `forbidden`,
  `read_only`), `SignInRefused { refusal: SignInRefusal, message }` (a machine refused a
  sign-in by passkey: another passkey it knows the person by, an unknown person, or no user
  verification), `Unreachable { message }` (no address answered a `reconnect`), `Local {
  message }`, `Closed`, `Demo` (a demo client sends nothing).

`Machine`, `ConnectionState` and `ConnectionQuality` are serde, for `Demo`.

### `auth` (Rust-only)

- `DeviceKey` — `generate()`, `from_pem(&str)`, `to_pem() -> &str`, `fingerprint() -> String`.
- `client_config(daemon_fingerprint: &str, device: &DeviceKey) -> anyhow::Result<rustls::ClientConfig>`.

### `wireguard` (Rust-only, for the daemon)

- `Tunnels` — the WireGuard configs imported in a profile, as tunnels opened by the first
  connection through each: `new(config_dir)`, `async connect(id, address)`, `async
  connect_covering(address)` (through the first config whose `AllowedIPs` cover it),
  `close_idle()`, `is_up(id)`, `announce(host_id, port, fingerprint)` (writes `gateway.json`,
  0600, by which the apps sharing the profile find the daemon: its port, its certificate and a
  new key), `admits(authorization)` (whether a client's `Authorization: Bearer` header holds
  that key), `allows(target)` (whether `target` is an address
  of a machine saved in the profile, or the socket under one's tunnel or relay URL). The
  daemon carries its own and its clients' connections through the machine's profile's configs
  with it.

## App lifecycle

An app calls `suspend()` when it goes to the background and `wake()` when it returns (the TUI
calls `wake()` on its reconnect key).

- Suspended, the client keeps connections that are up for as long as the OS lets the process
  run, but neither probes one nor replaces or retries one it loses until `wake()`.
- `wake()` reconnects disconnected machines at once. A connected one is checked: if it was
  silent for longer than its pings would have let it be (15 s on a good link in use, at most
  30 s; see Connection quality), as after a long suspension in which the OS may have killed the socket without
  either end noticing, it is replaced right away; otherwise it is pinged and replaced if the
  daemon shows no sign of life within 5 s. A healthy connection is kept.
- Subscriptions resume from the last seq held, so a suspension of any length shows no gap.

## Flaky networks

A connection that drops is ridden out, so an app shows nothing of a drop it can do nothing
about:

- For 5 s after a connection is lost or replaced, the machine still reads `Connected`, with its
  `address`, `quality` and live values (`resources`, `session_usage`, `hub`, `skills`,
  `session_skills`, `update`, `approvals`) as they were, while the client reconnects. A
  connection made within that time takes over unseen: `connection` never changes, and
  `quality.reconnects` counts it. Only a machine still without a connection after 5 s reads
  `Disconnected` or `Connecting`, and only then are its live values cleared. A `reconnect`
  that fails shows at once.
- On a connection that took over unseen, the live values of the one before are shown until the
  daemon has sent all of its own, then replaced by exactly those: nothing blinks empty, and
  nothing stale stays.
- The lists (`sessions`, `hosts`, `projects`, `accounts`, `providers`) are never emptied by a
  drop: each is replaced only by the daemon's next full list.
- A subscription's updates only ever extend its events by seq, and the streaming items stay as
  they were through a drop, until the daemon's snapshot of each replaces it or the event that
  ends it arrives. No update resets a transcript.
- A dead connection is found by its pings within 15 s (one every 10 s, 5 s for any sign of
  life), within 30 s on a slow link or once idle, and within 5 s of the user asking something
  of it: a command and a subscription probe the connection they are sent on. A slow link that
  still carries bytes is kept.
- A reconnect resumes every subscription, and the daemon replays them one after the other: a
  session's live events wait for its replay. The sessions an app said it shows, with
  `show_sessions`, go first, on the connection up when it says so and on each new one, so a
  prompt sent in the open session shows there about a round trip later, however much the
  other sessions have to catch up. An app calls `show_sessions` whenever the sessions on
  screen change, an empty list when none is.
- Commands wait out a drop and are resent with the same id on the next connection; the daemon
  applies an id once.
- A connection that ends within 30 s of being made did not work. The first such is replaced as
  any other; from the second in a row on, the client waits before each next one, 1 to 2 s
  doubling to 30 s, until a connection lasts: a network that lets a connection be made and
  then carries nothing is not asked for a new one, and all a daemon sends each, every few
  seconds. `wake()` still connects at once.
- A connection the client gives up tells the daemon why in its close frame, and the daemon
  logs it with the disconnect: a client that keeps reconnecting is diagnosed from the daemon's
  log.

An app needs no code for any of this. It should not add its own "reconnecting" state on top of
`connection`, nor drop what it shows when `connection` changes: what the machine lists stays
valid offline.

The offline cache lives in `<config_dir>/cache/`, one private file per machine: the role, the
session, host, project and account lists, and every event of the 20 listed sessions with the
newest events. `open` starts from it, so `machines()` and a subscription's first update show
the last known state at once, offline too. Live data always wins: the cache is read only when
a machine's supervisor starts, the daemon's lists replace the cached ones and its events extend
the cached ones by seq. It is saved every 30 s while something changed, when a connection
ends, and on `suspend()`; `forget` deletes it.

## Addresses

A machine's addresses are in order of preference. Connecting races them, the one that
answered last first and then the rest in their order: each starts 300 ms after the one before,
or as soon as every attempt so far failed, and the first to finish its hello wins. So a dead
address delays the next by 300 ms, not by the 10 s connect timeout. While one address has not
answered yet, one that failed is tried again, after 250 ms and then twice as long each time: an
address whose packets are lost does not hold up the one that refused for a moment. One
connection says hello, however many addresses got as far as their WebSocket upgrade: a daemon
sends its lists and every replay asked for to each hello it takes, so the rest are dropped
before they said one.

`sign_in` completes each address it is given (the default port, brackets around IPv6) and saves
them direct routes first: private network addresses (home, or a VPN into it such as UniFi
Teleport), then other addresses, then Tailscale ones (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`,
`*.ts.net`). After that `set_addresses` sets the order, and nothing re-sorts it.

A connection that works is kept: the route is picked again only when a connection is lost,
and on `wake()`, which an app also calls when the network changes. A wake only checks a
direct connection, and moves one through a hub home when home answers (see Through a hub).
`set_addresses` moves no connection that works, unless it dropped the connection's address,
which it replaces at once; the new order applies from the next connection on. A connection
that is lost is raced again with the address that answered last first, unless that is a
hub's route: then the machine's own addresses come first, so a connection lost through the
hub comes back home when home answers.

### Through a hub

An address may also be `hub://<host id>`: the route through that hub, one of this
client's machines. The client opens a connection to the hub at the hub's own addresses,
with this device's key for the hub, asks it for a stream to the machine, and runs its
ordinary connection to the machine inside: TLS pinning the machine's certificate, with this
device's key for the machine. The hub forwards bytes it cannot read, and the machine
authenticates the device as on a direct connection.

Nothing sets the route up. The client adds it, last, to every machine a hub of its lists
with `FleetHost::relay`, within a second, and saves it; it adds it again if removed while the
hub still relays there, and drops it when the hub is forgotten. `set_addresses` may
reorder it like any address. `share` leaves it out of the link.

The race above then gives the route its place: the machine's own addresses get their head
start, and the hub answers when they do not. A connection through a hub is the one
connection that is not just kept: on every `wake()` the client checks whether an address
before the route answers again, and moves there when one does. Nothing else moves it while
it works. `address` names the route in use, so an app can say that a machine is reached
through a hub.

`reconnect` replaces the connection now, whatever answers first: an app connects through a
chosen address by putting it first with `set_addresses` and then calling `reconnect`. A
dead first address falls back to the next after its 300 ms head start, so the answer says
which address the connection ended up on.

## Routes

`docs/remote-access.md` is the design. Every address is one of these `RouteKind`s, which is
also the order `sign_in` and a hello's new addresses sort into:

| `RouteKind` | Address |
| --- | --- |
| `HomeNetwork` | a private, link-local or `.local` address |
| `OwnVpn { tunnel }` | `wg://<tunnel>/<host:port>`: through an imported WireGuard tunnel (P27.3) |
| `Direct` | any other `host:port`: a port forward or TCP proxy |
| `SystemVpn` | a Tailscale address |
| `HubWireGuard` | `wg://hub/<ip:port>`, among a hub's addresses: herder's WireGuard on it (P27.4) |
| `Tunnel` | a tunnel's `wss://` URL |
| `Hub { hub }` | `hub://<host id>` |
| `CloudflareRelay` | `relay+wss://<worker host>`: the Durable Object relay (P27.5) |

`set_addresses` and the address forms the client adds by itself take the `wg://` and
`relay+wss://` forms once P27.3 and P27.5 land; until then `normalize` refuses them.

`set_route` pins or disables an address per machine: a pinned one is the only one dialled,
on every connect, wake and reconnect, and a dead pinned one is not fallen back from; a
disabled one is never dialled, nor by a `hub://` route through that machine.
`Machine::pinned_address` and `disabled_addresses` show the choices, which are saved with
the machine and dropped with the address.

`WireGuardTunnel` is `id` (as in `wg://<id>/…`: the import name's letters and digits,
lowercase, hyphens between), `name`, `endpoint`, `addresses` and `allowed_ips` (CIDR), `kind`
(`WireGuardKind::Imported`, or `Hub { host_id }`) and `up` (a connection or race is using
it). P27.1 added these, `RouteKind`, `RouteChoice` and the two `Machine` fields, which moved
`CLIENT_API_VERSION` to 24.

## Connection quality

A connection is pinged as soon as it is up and every 10 s after while in use. Once idle (no
command, subscription, terminal input or `wake()` for a minute) it is pinged every 25 s, or
more often on a slow link, whose pongs are waited for longer, so that its pings still find a
dead link within 30 s; never more often than every 10 s. The client cannot tell a cellular
link from any other, so this goes by idleness alone. What the user asks for next is a probe,
and the pings come every 10 s again. Each ping carries a fresh
payload and only its own pong answers it, so `Machine::quality` holds true round trips: the
latest, and the mean, shortest and longest of the last 20, all cleared when the connection
ends. A ping still unanswered when the next is due counts in `missed_pongs`; a probe, which a
`wake()`, a command and a subscription send, counts its round trip too. `connected_since` and
`reconnects` say how stable the connection is. Each pong updates the machine, so `Changes`
fires about every 10 s per connected machine, or 25 s once idle.

## Fleet links

A `herder://fleet` link names the person who shares it and one or more machines. `person`
gives the person's name, once, and each `passkey` the credential id of one of their passkeys,
base64url; it has at least one. They belong to no machine, and `share` puts them first. Each
machine is a group of query parameters: one or more `host` (`host:port`, tried in order), then
`fp` (SHA-256 of the daemon's certificate, lowercase hex), then an optional `name` to show for
it. A group is complete once it has hosts and `fp`, and the next `host` or `fp` after a
complete group starts the next machine; a `name` belongs to the group it follows:

```
herder://fleet?person=alice&passkey=<id>&host=192.168.1.5%3A7447&fp=<hex>&name=devbox&host=10.0.0.9%3A7447&host=%5Bfd00%3A%3A9%5D%3A7447&fp=<hex>&name=alice%27s+hub
```

A link without its person, as shared before version 20, does not parse.

A machine reached through a hub (a `hub://` host, written `hub://` alone for the link's own
hub, the machine with a pass) also has `id`, its host id. The hub has its sign-in pass (`get_sign_in_pass`; `docs/remote-access.md`,
Adding a device from anywhere): `wgkey`, `wgpeer`, `wgip`, `wghub`, `wgend` for a temporary
WireGuard peer, and `relay`, `token`, `until` for a 15-minute relay token. Like `name`, these
belong to the group they follow; a pass in part does not parse. A link without them, as shared
before version 26, parses with none.

`Client::share` makes one of every machine the device has saved, named as this device names
it, without the loopback addresses no other device reaches it at, nor this device's own
WireGuard routes. With a hub connected, it asks the hub for its sign-in pass and puts the hub
first with it; a hub that gives none leaves the link without one. It holds no code and grants
nothing: another device of the same person signs in to each machine with one of the person's
passkeys (`sign_in_shared` with each machine, in the link's order, and `link.person.passkeys`,
then `finish(SignIn::Passkey)`), synced to it,
and gets a key of its own on each, revocable on its own. Its challenge allows only those
passkeys (`allow_credentials`), so the device can name the passkey before Face ID and offers
no other. A machine that does not know the person refuses the sign-in.

## Signing in

A device signs in to a machine as a person: with that person's passkey when the machine knows
it, or to claim a machine that has no owner or to accept an invite. `Client::sign_in(hosts, fingerprint)` connects under a new device
key with `sign_in` set, and returns a `PendingSignIn` once the machine answers:

| Method | Does |
| ------ | ---- |
| `challenge() -> PasskeyChallenge` | What an existing passkey signs (`rp_id`, `challenge`, `expires_at`), bound to this connection (see Passkeys), and the passkeys `sign_in` allowed (`allow_credentials`, the platform's `allowCredentials`). |
| `challenge_with_hosts() -> PasskeyChallenge` | On a hub, `challenge` with the challenges of the hosts behind it after it, each bound to its host's certificate and this device's (a batch). Signed for `SignIn::Passkey`, `finish` signs in to the hub and then, through it and under the same device key, to each host with the same assertion: one Face ID for the hub and its machines. The same as `challenge` for any other machine. |
| `registration() -> Option<PasskeyCreation>` | What a new passkey is created from, to claim the machine or accept an invite with one; `None` while the machine takes neither. |
| `async finish(sign_in: SignIn) -> Result<Machine, Error>` | Sends `sign_in` (`Passkey`, `ClaimOwnership` or `AcceptInvite`), and once the machine says hello saves it, replacing it if paired before. Fails with `Rejected` when the machine refuses (e.g. `forbidden` for a bad assertion or code), `Local` for `StartLogin`, and `Closed` when called again. |

A terminal, which holds no passkey, signs in with `Client::log_in` instead, as `herder login`
does: it shows the code as a `herder://login` link and QR, and an app of the person approves it
with `send(host, ApproveLogin { code, assertion })`. Given a fleet link's machine, it goes
through the same routes as `sign_in_shared`: a hub through its sign-in pass, then this device's
own WireGuard key and relay token, and the machines behind the hub through `hub://`.

The code is bound to the connection (`herder_protocol::login_code`): the device commits to a
nonce in `start_login`, the machine answers `login_seed` with a seed, the device reveals
the nonce (`reveal_login`), the machine answers `login_request` once it waits for the code,
and both make the code from the seed, the nonce, the machine's
certificate fingerprint as the device pinned it and the device's own. A fake machine relaying a
login to a real one gets the real seed only after committing to its nonce, and the device's
nonce only after sending its own seed, so the code its victim shows is not the one the real
machine waits for under the fake machine's key.

Links of one machine with a code take the form of a fleet link's group with a `code` after its
`fp`, with their own host part:

```
herder://login?host=10.0.4.17%3A7447&fp=<hex>&code=K7Q-4PD
herder://own?host=10.0.4.17%3A7447&fp=<hex>&code=K7Q-4PD&name=new-server
```

## Demo

App Review, and anyone without a daemon, can try the apps on a demo fleet. The fleet is
`fake_daemon --demo` (herder-ffi's examples), recorded by `fake_daemon --record-demo`: a client
paired with all of it, each machine as `machines()` lists it, every session's events, and the
answers to the commands the apps send to read (`list_people`, `list_bots`, `get_settings`,
...). The apps bundle that JSON and open it with `open_demo`.

- Machines show as `Connected`, with what was recorded; nothing connects, retries or saves.
- `subscribe_session` streams the recorded events in one first update.
- `show_sessions` does nothing.
- `send` returns the recorded answer to an equal command; any other command, and
  `open_terminal`, `attach_terminal`, `reconnect`, `sign_in`, `log_in`, `rename`,
  `set_addresses` and `forget`, fail with `Error::Demo`, which the apps show as "This is a
  demo; nothing is sent". `synced` returns at once, and `share` fails with `Local`.

## Diagnostics

Sharing diagnostics is off until the person turns it on, with one switch in an app and
`[telemetry]` in a daemon's `daemon.toml`. herder's privacy page lists exactly what is sent.

- `set_diagnostics(Some(Diagnostics { install_id, sentry_dsn, posthog_token }))` turns it on
  for the whole process, every `Client` in it; `set_diagnostics(None)` turns it off at once,
  dropping whatever was not sent yet. The app keeps the switch and its install id, and calls
  it at launch and whenever the switch moves.
- One trace follows a command from the app through the client core and the network to the
  daemon, the session and the agent CLI: `send_traced` takes the app's span as a W3C
  `traceparent`, and the command carries it to the daemon as `Command.trace`. While the
  process shares nothing, no command carries a trace. A daemon that shares nothing, or one
  before traces, ignores it. A reply needs no trace of its own: it answers its command by id,
  and the events a command causes are the session's, shared by every client and replayed
  later, so they carry none; the daemon's spans for them join the command's trace.
- A daemon's own sharing is `DaemonSettings.telemetry`: `enabled`, off by default, and `dsn`,
  the Sentry DSN, the build's own when absent. An owner turns it on or off with
  `SetSettings`; it applies at once, without `restart_required`.

## Passkeys

On a machine where the device acts as a person, opening or attaching a terminal and every
change to secrets need a fresh passkey assertion.

- A client opened with `open_with_passkey` says so in its hello. `send`, `open_terminal` and
  `attach_terminal` send such a command without an assertion first. The machine runs it when
  it needs none: a re-attach of a terminal this device opened or attached since the machine
  started, as after a reconnect, which so asks for no Face ID. Otherwise it refuses with
  `assertion_required`, and the client asks for a `passkey_challenge`, has the
  `Authenticator` sign it, and sends the command once more with the assertion. A cancelled
  Face ID fails the call with the authenticator's error.
- Its machines list what the person's devices without a passkey ask for, in
  `Machine::approvals`; the app shows each and settles it with `approve_action` (Face ID) or
  `refuse_action`. A request closes, and leaves the list, once settled on any device or
  expired (two minutes).
- A client opened with `open`, such as the TUI, has no passkey. The machine holds such a
  command and asks the person's apps instead; the call returns once one approves it, or
  fails with `Rejected` (`forbidden`) once refused or expired, or at once when no app of the
  person is connected.

| Rust | Does |
| ---- | ---- |
| `trait Authenticator: Send + Sync { fn assert(&self, host_id: HostId, challenge: PasskeyChallenge) -> Assertion }` | Signs `challenge`, asking the user; `Assertion` is a boxed `Send` future of `Result<PasskeyAssertion, Error>`. |

Every challenge the client hands out is bound to its connection already: the
`passkey_challenge` answer from `send`, `PendingSignIn::challenge`, and what `Authenticator`
is given. Its `challenge` is `herder_protocol::bind_passkey_challenge` of the machine's
challenge, the machine certificate fingerprint this device pinned, and this device's own
certificate fingerprint. An app passes it to the platform authenticator as it is, and a batch
(one Face ID over several machines) is the bound challenges one after the other. A machine
refuses an assertion handed in by any other device, or bound to another certificate, so a fake
machine that relays a real one's challenge signs nobody in there.

## Changes in version 35

| Before | Now | Why |
| ------ | --- | --- |
| A new device signed in to the machines behind a hub with a second assertion, once on the hub | `PendingSignIn::challenge_with_hosts()`: the hub carries its hosts' challenges (`SignInChallenge::hosts`), and `finish` with an assertion over it signs in to them too | One Face ID for the hub and its machines (#1144). Additions only; `ServerMessage::SignInChallenge` has a new `hosts` field, which breaks a struct literal. |

## Changes in version 34

| Before | Now | Why |
| ------ | --- | --- |
| `Tunnels::announce(host_id, port)`; a client went through the daemon on its device only once signed in to it as an owner | `Tunnels::announce(host_id, port, fingerprint)` and `Tunnels::admits(authorization)`: the note carries the daemon's certificate and a key, and any client sharing the profile goes through the daemon by that key, read again before each connection | A new Mac's app signs in to its hub before it is signed in to its own daemon; it opened its own tunnel under the daemon's WireGuard key, and the router's one peer for that key went back and forth, cutting both. |

## Changes in version 33

| Before | Now | Why |
| ------ | --- | --- |
| Every client opens its own connections | On a device that runs a herder daemon, every socket goes through it (`/gateway/`); `Client::gateway()` says how connections leave the device; `wireguard::Tunnels` is public for the daemon | The daemon is the brain (#1107): one set of outside connections and one VPN config per machine. Additions only. |

## Changes in version 30

| Before | Now | Why |
| ------ | --- | --- |
| A claim (`PendingSignIn::finish` with `SignIn::ClaimOwnership`) only claims | It also trusts the claimer's other devices as their hub lists them (`ClaimOwnership::devices`, filled in when empty) and links the machine to that hub; `SignIn::ClaimOwnership` has a new `devices` field | A new machine joins every device of yours (`docs/remote-access.md`). The new field breaks a struct literal. |
| A machine is added only by signing in | A host a connected hub lists with its fingerprint (`FleetHost::fingerprint`, `addresses`) is tried with this device's key for the hub and added once it takes it; `Client::forget` keeps it from coming back, `Client::unforget` lets it | The same. `UserDevice::fingerprint` and `FleetHost`'s new fields break struct literals. |

## Changes in version 29

| Before | Now | Why |
| ------ | --- | --- |
| `Client::log_in(hosts, fingerprint, shown)` | `Client::log_in(machine: FleetMachine, shown)`, and the code is bound to the connection | A terminal or the Linux app joins from a fleet link through the hub's sign-in pass, and a login relayed by a fake machine signs nobody in. Rust-only. |

## Changes in version 28

| Before | Now | Why |
| ------ | --- | --- |
| `Client::list_aws_profiles`, `Client::aws_sso_login`; `CommandBody::ListAwsProfiles`, `AwsSsoLogin`; `CommandResult::AwsProfiles`; `TerminalPurpose::AwsLogin`; `AwsProfile`, `AwsDeviceCode` | — | AWS sign-in was dropped: herder no longer runs `aws sso login` for the owner. Removed variants break exhaustive matches. |

## Changes in version 27

| Before | Now | Why |
| ------ | --- | --- |
| `PasskeyChallenge::challenge` from `send(PasskeyChallenge)` and `PendingSignIn::challenge` is the machine's own | It is bound to the connection (Passkeys) | A passkey sign-in could be relayed from a fake machine to a real one. An app that signs what it is given keeps working; one that rebuilt the challenge breaks. |

## Changes in version 21

| Before | Now | Why |
| ------ | --- | --- |
| — | `Error::SignInRefused { refusal, message }` | A machine says why it refused a passkey: it knows the person by another passkey, does not know them, or the user was not verified. A new variant breaks exhaustive matches. |

## Changes in version 20

| Before | Now | Why |
| ------ | --- | --- |
| `share() -> Option<FleetLink>` | `async share() -> Result<FleetLink, Error>` | The link names the person, as their machines list them, so `share` asks them. |
| `FleetLink { machines }` | `FleetLink { person, machines }`, `FleetPerson` | The receiving device names who shared it and restricts the passkey assertion to theirs. |
| `sign_in(hosts, fingerprint)` | `sign_in(hosts, fingerprint, passkeys)` | The challenge allows only the link's person's passkeys (`PasskeyChallenge::allow_credentials`). |

## Changes in version 18

| Before | Now | Why |
| ------ | --- | --- |
| — | `Client::open_demo`, `Demo`, `DemoMachine`, `DemoAnswer` | App Review has no daemon: the apps open a recorded demo fleet instead of an empty Fleet. |
| — | `Error::Demo` | What a demo answers to anything it would have to send. A new variant breaks exhaustive matches. |
| — | `Machine`, `ConnectionState`, `ConnectionQuality` derive `Serialize`, `Deserialize` | A `Demo` holds machines as listed. |

## Changes in version 17

| Before | Now | Why |
| ------ | --- | --- |
| `Client::pair`, `PairingUri`, `PairingLink`, `PairResult` | — | Daemons mint no codes for devices any more: people sign in with their passkey, terminals with `herder login`. |
| `async share() -> Result<SharedLink, Error>`, `SharedLink`, `SkippedMachine` | `share() -> Option<FleetLink>`, `FleetLink`, `FleetMachine` | Another device of yours signs in to each machine with your passkey, so the link carries addresses and fingerprints only, and needs no machine to answer. |
| `Error::Pairing { message }` | — | Nothing pairs by code. |

## Changes in version 16

| Before | Now | Why |
| ------ | --- | --- |
| — | `Machine::person_id: Option<PersonId>` (`ServerHello.person_id`) | The People page marks you by the person each machine says you are, not by guessing from devices and roles. A new field breaks code that builds a `Machine`. |

## Changes in version 15

| Before | Now | Why |
| ------ | --- | --- |
| — | `Client::open_with_passkey`, `Authenticator`, `Assertion` | A person's terminal and secret commands need a fresh assertion; the app signs them with Face ID through this callback. |
| — | `Machine::approvals: Vec<ApprovalRequest>` | The app shows what a terminal without a passkey asks to do. A new field breaks code that builds a `Machine`. |
| — | `Client::approve_action`, `Client::refuse_action` | The app settles those requests. |

## Changes in version 14

| Before | Now | Why |
| ------ | --- | --- |
| `OwnUri { hosts, fingerprint, code }` | `OwnUri { hosts, fingerprint, code, name: Option<String> }` | `herder service install` prints the machine's name in its `herder://own` link, and the app shows it while it asks to become the owner. One type now formats the link the CLI prints and parses it in the app. A new field breaks code that builds an `OwnUri`. |

## Changes in version 13

| Before | Now | Why |
| ------ | --- | --- |
| — | `Machine::herder_version: Option<String>` (`ServerHello.herder_version`) | Apps tell a daemon that updates from a client from one too old to, and confirm the version an update restarted on. |
| — | `Client::sign_in`, `PendingSignIn`, `Client::log_in` (Rust-only), `LoginUri`, `OwnUri` | People sign in to machines with passkeys (P17): an app with its passkey, a terminal by an app's approval. Additions only, so the version stays. |
| — | `Machine::update: Option<UpdateStage>` | Owners update a machine's herder from the app (`send(host, UpdateDaemon { when })`) and follow it: waiting for turns to end, downloading, restarting, up to date or failed. A new field breaks code that builds a `Machine`. |

## Changes in version 12

| Before | Now | Why |
| ------ | --- | --- |
| `CommandResult::UsageSummary { period, since, totals }` | `CommandResult::UsageSummary { period, since, totals, failovers }` (`FailoverTotal`) | Apps show each account's limit hits and failovers next to its tokens and cost. The wire change is additive (protocol 5); a new field breaks native code that matches the variant. |
| — | `Client::list_aws_profiles`, `Client::aws_sso_login` | The owner signs every machine in to AWS IAM Identity Center from the app, approving each device code in a browser. |

## Changes in version 11

| Before | Now | Why |
| ------ | --- | --- |
| — | `Machine::providers: Vec<ProviderStatus>` | Apps show whether each CLI is on the machine and whether herder can install or update it. A new field breaks code that builds a `Machine`. |
| — | `Client::install_provider` | Owners install or update a provider in a relayed terminal, never silently. |
| — | `provider_catalog`, `catalog_entry`, `CatalogEntry`, `CatalogModel`, `next_account_id`, `provider_hints`, `ProviderHint`, `ProviderHintKind` | The TUI and the apps share one provider and model list, and the same used-elsewhere lines. |

## Changes in version 10

| Before | Now | Why |
| ------ | --- | --- |
| — | `Machine::skills: Option<SkillsStatus>`, `Machine::session_skills: HashMap<SessionId, Vec<SessionSkill>>` | Apps show the skill library, its sync state on each machine, and the skills each session has. New fields break code that builds a `Machine`. |

## Changes in version 9

| Before | Now | Why |
| ------ | --- | --- |
| — | `Client::reconnect` | Users switch a machine to a chosen address now, and see whether it answered. |
| — | `Error::Unreachable { message }` | `reconnect` says why no address answered. A new variant breaks an exhaustive `match`. |

## Changes in version 8

| Before | Now | Why |
| ------ | --- | --- |
| — | `Client::fork_session` | Hand a session off to another machine without a hub: the client relays its history from the machine it runs on. |
| — | `Client::set_addresses` | Users add addresses (a Tailscale name, a port-forward) and choose which route comes first. |
| — | `Machine::address: Option<String>` | Apps show which route the connection uses. A new field breaks code that builds a `Machine`. |

## Changes in version 7

| Before | Now | Why |
| ------ | --- | --- |
| `pair(link) -> Result<Machine, Error>` | `pair(link) -> Result<Vec<PairResult>, Error>` | A link may name several machines; each pairs or fails on its own. |
| — | `share() -> Result<SharedLink, Error>`, `PairingLink`, `SharedLink`, `SkippedMachine`, `PairResult` | Pair another device with every machine this one has, from one QR code. |

## Changes in version 6

| Before | Now | Why |
| ------ | --- | --- |
| — | `Account::config_dir: Option<String>` | Owners see and change where an account's configuration lives. A new field breaks code that builds an `Account`. |

## Changes in version 4

| Before | Now | Why |
| ------ | --- | --- |
| — | `Machine::hub: Option<HubStatus>` | Apps show what a hub holds and how far behind each host's replication is. A new field breaks code that builds a `Machine`. |

## Changes in version 3

| Before | Now | Why |
| ------ | --- | --- |
| — | `Machine::quality: ConnectionQuality` | Apps show each machine's latency and stability, to diagnose a slow or flaky connection. |
| a connection is first pinged 15 s after it is up | at once, with a payload its pong is matched by | The round trip is known as soon as the connection is. |

## Changes in version 2

| Before | Now | Why |
| ------ | --- | --- |
| — | `Client::suspend()` | Apps tell the client they went to the background: it saves the offline cache and stops retrying. |
| `wake()` reconnects disconnected machines | it also probes connected ones and replaces a dead connection | A socket the OS killed during a suspension looks connected until the daemon is asked. |
| a new `Client` starts empty | it starts from the offline cache | Apps open instantly, offline too. |

## Changes in version 1

Version 1 is the first frozen API. Compared with the code before it:

| Before | Now | Why |
| ------ | --- | --- |
| `&HostId`, `&SessionId`, `&TerminalId` arguments | owned `HostId`, `SessionId`, `TerminalId` | UniFFI passes records and custom types by value. |
| `Client::open(config_dir: PathBuf, ..)` | `config_dir: String` | UniFFI has no path type. |
| `Changes::next() -> Option<()>` | `-> bool` | `Option<()>` has no foreign equivalent. |
| `Error::InvalidLink(String)`, `Pairing(String)`, `Local(String)`, `UnknownMachine(HostId)`, `Rejected(ErrorInfo)` | named fields: `{ message }`, `{ host_id }`, `{ info }` | Foreign enums get named, not positional, fields. |
| `TerminalEvent::Output(Vec<u8>)` | `Output { data }` | Same. |
| `auth::PairingUri`, `FromStr::Err = anyhow::Error` | `PairingUri` at the crate root, `Err = Error` (`InvalidLink`) | Apps parse links to confirm them before pairing, as the TUI does; `auth` is Rust-only. |
| — | `CLIENT_API_VERSION`, `public-api.txt`, `#![warn(missing_docs)]` | The freeze itself. |

Provider-native sub-agent transcript items carry `Item::parent_call_id`, the `ItemId` of
 their spawning tool call in the same turn. `None` identifies the main conversation.
Clients must group these items beneath their call instead of mixing their text into the
main conversation. This reference is preserved in durable events, offline caches and
streaming snapshots. Claude emits completed nested messages live; nested token deltas
are not currently exposed. These are parts of the parent session, not separate sessions.

### Agent message attribution (client API 5)

`Item.agent_message` is optional authenticated same-host sender metadata: sender session,
caller-chosen delivery ID, trusted relay hop count, and a permission ceiling retained while
queued. The daemon alone sets it on user-message items, with no human `Event.by`. Provider
items cannot set it. Clients label these prompts as sent by another agent and must not match
them against pending human outbox entries. Older human prompts omit this field.

### Follow-ups

`Item.follow_up` (`FollowUp`) marks a user-message item the daemon sent on its own, to prompt
an idle agent: its `reason` (`FollowUpReason`: `ci_failed`, `ci_passed`, `conflicting`,
`changes_requested` or `stalled`), and the pull request `pr` and its `head_sha` when the
follow-up is about one. Only the daemon sets it, with no `Event.by`; provider items cannot.
Clients label these prompts as sent by herder and must not match them against pending human
outbox entries. Items journaled before it existed omit it. `PullRequest.head_sha` (the head
commit) and `unresolved_threads` (review threads not resolved) are optional, absent where
the daemon has not recorded them.

The MCP `send_session` tool accepts a destination session, text and stable `message_id`.
It does not create a child or change task ancestry. Its acceptance means persisted normal
queue delivery; it promises neither immediate execution nor an automatic reply. Retries of
the same sender/destination/key do not create a second queued or journaled prompt, even
after a queued message was discarded by archiving. Durable receipts retain the accepted key. Different
text under a used key fails. Self-send, read-only targets, permission escalation and relay
chains beyond eight hops are refused. Existing child send/spawn retain their restrictions
and carry the same provenance so they cannot reset relay depth. A human prompt resets it.

### Prompt queue

A prompt sent while a turn runs waits in the daemon's queue for its session.
`SessionHead.queue` lists the waiting prompts in the order they will run, each a
`QueuedPrompt` with its `prompt_id`, `text`, image and file counts, and sender: the user `by`, or the
`agent_message` of another agent's message. A prompt leaves the queue as its turn starts. The
queue arrives with the session list (`Machine::sessions`), which every client gets again
whenever any session's queue changes; a hub lists none.

Whoever may `SendPrompt` to a session may edit its queue, messages from other agents
included:

- `RemoveQueued { session_id, prompt_id }` drops a prompt without running it.
- `MoveQueued { session_id, prompt_id, before }` moves it just before the queued prompt
  `before`, or to the end when `before` is absent.
- `SendQueuedNow { session_id, prompt_id }` runs it next, ahead of the rest, which keep
  their order: it interrupts the running turn (or cancels a retry waiting for a usage limit
  to reset).
- `MergeQueued { session_id, prompt_ids }` merges the listed prompts into one, so they run
  as one turn: it keeps the first one's `prompt_id` and place, joins their texts in the
  listed order with a blank line between them, and carries all their images and files in
  that order, each prompt's `[Image #N]` markers renumbered to count across the merged
  prompt's images. The daemon merges them because clients see only image and file counts.
  Fewer than two prompts, one listed twice, a message from another agent (merging would lose
  who sent it), prompts different users sent, or images and files over
  `MAX_PROMPT_ATTACHMENT_BYTES` together are refused with
  `bad_request`. Listing the prompts the client saw, rather than "the whole queue", means a
  prompt queued or started meanwhile is never merged by surprise.

Each answers `Applied`. A prompt that has started is refused with `conflict`, and an unknown
one with `not_found`.

### Account settings (client API 6)

`Account.config_dir` exposes the host-local configuration directory (absent means the
provider default). `send(host, SetAccountSettings { account_id, label, config_dir })`
updates the label and directory for an existing account; only owners may do this.
The daemon persists configuration and broadcasts the refreshed account list. Labels
must be non-empty. Directory changes require all sessions on the daemon archived;
provider and account id cannot be changed. No provider credentials are exposed.
The wire change is additive (protocol 4); the native record shape changes (client API 6).

`Account.fallback` marks a fallback-only account: the daemon picks it for a new session by
provider, a failover or a title only once every other account of its provider is at its
limit or logged out; naming it still uses it. `SetAccountSettings { .., fallback }` changes
it, and leaves it as it is when absent. The wire change is additive (protocol 5).

### Turn limit

`Machine::resources` carries the host's `max_turns`, with its `running_turns` and
`waiting_turns`. `send(host, SetResourceLimits { max_turns })` changes the limit live; only
owners may do this. It must be 1 to `herder_protocol::MAX_TURNS_LIMIT`, else `bad_request`.
Raising it starts waiting turns at once; lowering it stops no running turn. The daemon keeps
the limit in its config and sends every client the new `resources`. The wire change is
additive (protocol 4) and this API is unchanged.

### Daemon settings

`send(host, GetSettings)` answers `Settings`: every daemon-wide setting of the daemon's config
file as a `DaemonSettings` (listen address, log, provider binaries, task, failover, title,
resource, project-discovery and follow-up settings, and what a hub backs up or keeps), with the
read-only `data_dir` and `is_hub`, and `restart_required` when the file holds settings not
in effect yet. `send(host, SetSettings { settings })` writes the values that changed, in
place, and answers the same way; a value the daemon cannot run with is refused with
`bad_request`, changing nothing. The turn limit applies at once; the rest after
`send(host, RestartDaemon)`, which answers `Applied` and restarts the daemon; clients
reconnect as after any restart. Accounts, projects and the hub link keep their own commands.
Only owners may do any of this. The wire change is additive (protocol 4) and this API is
unchanged.

`DaemonSettings.public_addresses` is where other devices reach the daemon from outside its
networks: the `host:port` of a port forward, a TCP proxy or a VPN, or the `wss://` URL of a
tunnel that unwraps HTTPS, such as a Cloudflare Tunnel (`docs/public-access.md`). An owner
adds or removes one by sending `SetSettings` with the list changed; the daemon normalizes
each as `Machine::addresses` holds them (a host gets port 7447, `https://` becomes `wss://`),
refuses loopback, duplicates and anything else with `bad_request`, and applies the change at
once, without `restart_required`. Its hello, invites and claim links name them after its
`listen` addresses. A connected client follows what each hello names: an address new since
the last hello joins `Machine::addresses` in its kind's place (LAN, other, Tailscale, tunnel,
hub), one the daemon stopped naming leaves them unless the connection came in on it, and the
ones the user added or removed stay as the user left them. So every device dials a public
address an owner set once, with nothing to type.

`DaemonSettings.telemetry` is whether the daemon shares diagnostics (`enabled`, off by
default) and the Sentry DSN it sends to (`dsn`, the build's own when absent); see
[Diagnostics](#diagnostics). It applies at once, without `restart_required`.

### Headers a proxy in front of a tunnel wants

`Client::set_address_headers(host, address, headers)` sends `headers` on the WebSocket upgrade
of `address`, one of the machine's tunnel URLs, from the next connection on: what a proxy in
front of the tunnel admits a request by, such as a Cloudflare Access service token
(`CF-Access-Client-Id`, `CF-Access-Client-Secret`), or a header an nginx or Caddy in front
checks. An empty map removes them. They are kept in this device's profile only, with its
device keys, and never reach the daemon through herder: it sees only the connection inside
the tunnel (its tunnel listener ignores what a proxy passes on), and a shared link names
addresses, not headers. A name that is not valid HTTP, one the upgrade sets itself (`Host`,
`Origin`, `Connection`, `Upgrade`, `Sec-WebSocket-*`, ...), a value that is not a header
value, or an address that is not one of the machine's tunnels is refused with `Local`.
Removing an address removes its headers. `Machine::address_headers` lists, per address, the
names it sends, lowercase; the values are not read back. A proxy that refuses the upgrade
(a redirect, 401 or 403) shows in the address's error: with no headers set it says to set
them, with some it names them and says to check them. P26.2 added this; the new `Machine`
field moved `CLIENT_API_VERSION` to 23.

### Signing in to a front door with a browser

A tunnel address may sit behind a login proxy that people sign in to, such as Cloudflare
Access with an identity provider, rather than one that takes a service token. Such an
address is a front door. `Machine::front_doors` lists them: each `FrontDoor` has the
`address`, when the token of the latest sign-in expires (`expires_at`, `None` before the
first), and `sign_in`, which is true while the person should sign in. That is when the proxy
turned the latest upgrade away to its login (a redirect to `*.cloudflareaccess.com`, or a
refusal of the token sent) or when the token expired. An app offers "Sign in", or "Sign in
again" once `expires_at` is known. Machines and other devices without a person keep using
service tokens through `set_address_headers`.

`Client::begin_front_door_sign_in(host, address)` starts one, as `cloudflared access login`
does. It asks the address's host which Access application guards it, then makes an X25519
key pair for this sign-in only. It returns a `FrontDoorSignIn`, whose `url()` is the
application's login page (`/cdn-cgi/access/cli`, naming the public key). An app opens that
page in a browser: an `ASWebAuthenticationSession` on Apple platforms, closed once `finish`
returns, or the system browser from a terminal. `finish()` long-polls Cloudflare's transfer
service for up to ten minutes. Once the person has signed in, the service hands over the
application token sealed to the key (NaCl `crypto_box`), so only this device can open it.
`finish()` then keeps it as the address's `cf-access-token` header, next to its other
headers, and dials again. It fails with `Local` for an address that is not one of the
machine's tunnels, and with `Unreachable` when the host does not answer, no Access
application guards it, the transfer service fails, or nobody signs in in time. A sign-in
finishes once; calling `finish` again fails with `Closed`. The token stays in this device's
profile and goes only to that address's proxy, as other headers do. Login proxies other than
Cloudflare Access (Authelia, oauth2-proxy) take headers through `set_address_headers` for
now. P28.7a added this; the new `Machine` field moved `CLIENT_API_VERSION` to 25.

`DaemonSettings.mcp_servers` is the user's MCP servers, which every session's agent gets next
to herder's own, whatever its provider and account: each a `McpServerSettings` with a `name`
(ASCII letters, digits, `-` and `_`, unique, never `herder`), `enabled`, an optional `project`
whose sessions alone get it, and a `transport`: `McpTransport::Stdio { command, args, env,
secrets }`, a program the agent runs, whose `secrets` (`SecretRef`, `NAME` or `set/NAME`) come
from the host's hub as variables of their names; or `Http { url, headers }` and
`Sse { url, headers }`, a server at a URL. A client lists them from `Settings`, and adds,
changes, removes or toggles them by sending `SetSettings` with the list changed; an invalid
server, or a name used twice, is refused with `bad_request`. A change applies without a
restart, to each session's agent from its next start, so it does not set `restart_required`.
`env` and `headers` are kept in the daemon's config file as given, and sent back to owners. A
header value may hold `{secret:NAME}` or `{secret:set/NAME}` placeholders, such as
`Bearer {secret:linear/API_KEY}`: the daemon fills them in from the host's hub, for the
session and under its grant, each time a session's CLI starts, so one key in a set granted to
several hosts serves all of them. A malformed placeholder is refused with `bad_request`. A
server whose secrets the hub does not hand out is left out of that run, and the session's
transcript says so with a `herder_mcp` tool call and its failed result, naming the server and
the secret, never a value.

### Updating a machine's herder (client API 13)

`send(host, UpdateDaemon { when })` updates the daemon's herder to the latest release, as
`herder update` does on the machine, and restarts it, and an installed hub next to it,
onto the new binary; owners only, and never an agent. It answers `Applied` once the update
started, or is refused with `unsupported` when the daemon does not run as the service herder
installed or cannot write its binary, and with `conflict` while an update runs. Its stages
arrive in `Machine::update`: `WaitingForIdle { running_turns }` (with `when: Idle`, until no
turn runs; no new turn starts meanwhile), `Downloading { from, to }`, `Restarting { from, to }`
just before the restart, `UpToDate { version }`, or `Failed { reason }`, which changed nothing.
`UpdateDaemon { when: Now }` sent while one waits for its turns starts it at once. After the
restart the client reconnects as after any, and `Machine::herder_version` shows the version it
runs: a daemon's hello names it in `herder_version`, which daemons before `UpdateDaemon` leave
out, so a client knows to offer `herder update` on the machine instead.
The wire change is additive (protocol 5).

### Turn usage (client API 10)

`EventBody::TurnCompleted` carries an optional `usage` (`TurnUsage`): the turn's input,
output, cache-read and cache-write tokens, and its cost in US dollars, with `cost_estimated`
set when herder priced the tokens itself rather than taking the provider's figure. It is
absent when the provider reported nothing, and in turns journaled before it existed.
`send(host, GetUsageSummary { period })`, with `period` one of the last 24 hours, 7 days,
30 days or the current UTC calendar month, answers `UsageSummary { period, since, totals }`:
one `UsageTotal` per account and model with a turn on that daemon's host in the period.
Owners and members may ask; each daemon answers for its own host, and a client adds its
machines' answers up. The wire change is additive (protocol 4); the native shape of
`TurnCompleted` and `CommandResult` changes (client API 10).

`UsageSummary.failovers` (client API 12) has one `FailoverTotal` per account with a limit hit
or failover on that daemon in the period: `limit_hits`, the turns that failed with
`limit_reached` on it, retries included; `failovers_out`, the sessions the daemon moved off
it after a limit hit; and `failovers_in`, those it moved onto it. A switch a user makes is no
failover. Each daemon counts its own journal, a fork's copy of another session's history
left out, so a client adds its machines' answers up as it does `totals`. A daemon from before
it answers none.

`send(hub, GetHubUsage { period })` asks a hub, owners only, for what each of its provider
logins was used for over `period` on every host that replicates to it, and answers
`HubUsage { period, since, totals, failovers }`. Each `HubUsageTotal` is one login (`pin`, as
`ProviderLogin.pin` has it), host, UTC day (`YYYY-MM-DD`) and model, its `usage` the
`UsageTotal` of the host's account on the login, `vault-<pin>`; each `HubFailoverTotal` is one
login's limit hits and failovers on one host. The hub counts a host's replicated journal as
the host counts its own, so a host's `HubUsage` rows add up to the rows of its own
`UsageSummary` for its `vault-` accounts; a host that has not replicated yet, or whose
sessions the hub dropped after its retention period, counts less. The login's limit windows
are its `ProviderLogin.usage` (`ListProviderLogins`). A daemon that is not a hub refuses it
with `unsupported`. The wire change is additive (protocol 6).

### What a machine lacks to get a project (client API 31)

`Machine::needs` lists what the machine lacks to get a project's code, as its daemon last
said with its providers, rechecked every minute: `HostNeed::DeveloperTools` while a Mac
lacks Apple's developer tools, which git comes with and `send(host, InstallDeveloperTools)`
asks it to install; `HostNeed::Git` while any other machine has no git; and `HostNeed::Github` while GitHub takes neither its SSH key nor a signed-in `gh`. A clone
says which one it failed on: `CloneProject` is refused with `ErrorCode::NeedsDeveloperTools`
or `NeedsGithub`, its message the host's own words. A GitHub repository named by its SSH URL
is cloned over HTTPS when GitHub does not take the machine's SSH key, with `gh`'s
credentials when it has `gh`, so a public repository clones on a machine with neither. The
wire change is additive (protocol 6); the new `Machine` field moves `CLIENT_API_VERSION` to 31.

### Devices join the hub's WireGuard on their own (client API 32)

`Client::set_hub_wireguard` is gone: there is no per-device switch. On each connection to a
hub, the client asks it `GetRemoteAccess`; while its WireGuard is on and this device has no
current key there (`WireGuardOffer::enrolled` false, or a saved enrollment for another
endpoint), it makes a key, enrolls it (`EnrollWireGuard`) and saves the enrollment with the hub
and its `wg://hub/<hub address>` route; while it is off, the device forgets its enrollment and
that route. A `SetRemoteAccess` sent through the client asks again at once, so the owner's own
device follows the change without reconnecting. No wire change; removing the method moves
`CLIENT_API_VERSION` to 32.
