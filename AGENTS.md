# AGENTS.md

Working rules for every agent and human contributing to herder. Many agents work on this
repo in parallel; these rules keep that safe. Follow them exactly.

## Work unit

- One work item = one branch = one PR. P32 uses the GitHub issues under
  [P32 · Web artifacts](https://github.com/herder-sh/herder/issues/878).
  Existing Basecamp work stays on its original todo unless it explicitly points to a replacement.
- Before starting, read the work item, its parent spec, and any prerequisites. Confirm that the
  scope and “Done when” criteria authorize the change. Record approved changes to decisions
  in the spec and affected issues so the next agent can pick up the work.
- Branch name: `p<phase>-<n>-<slug>`, e.g. `p1-6-claude-adapter`.
- PR title starts with the work item code: `P1.6 · Claude adapter`.
- Link the work item in the PR and explain how you verified its “Done when”. For GitHub
  issues, use `Closes #<number>`.
- Keep the GitHub Project status current as work starts, reaches review, or merges. If
  Project access is unavailable, link the draft or review PR to the issue so progress is visible.
- Branch from the latest `origin/main`, using `git worktree add`. Rebase before you push.
- Once the PR is merged or closed, remove its worktree with `git worktree remove`. The branch
  stays; each worktree's `target/` holds 10-25 GB.

## Stay in your lane

- Touch only the crates and directories your work item names.
- Public contracts change only in their own `[CONTRACT]` work item. Never change one in passing:
  - anything in `herder-protocol`
  - the `herder-store` schema
  - the adapter trait in `herder-adapters`
  - the public API of `herder-client-core`
- If your work item cannot be done without a contract change, stop and say so in the PR.

## Crates

| Crate                | Responsibility                                               |
| -------------------- | ------------------------------------------------------------ |
| `herder-protocol`    | Wire/protocol types and their JSON Schema                    |
| `herder-store`       | SQLite append-only event journal and projections             |
| `herder-adapters`    | Provider adapter trait, vendor adapters, fake adapter        |
| `herder-wireguard`   | Userspace WireGuard tunnels and endpoint (boringtun, smoltcp) |
| `herder-daemon`      | Daemon runtime, WebSocket server, sessions                   |
| `herder-tasktools`   | MCP tool definitions agents use to run multi-agent tasks     |
| `herder-telemetry`   | Opt-in diagnostics: Sentry traces, PostHog measurements      |
| `herder-client-core` | Shared client core for the TUI and native apps               |
| `herder-tui`         | ratatui client                                               |
| `herder`             | The single binary: `herder daemon`, bare `herder` = TUI      |

The native apps (macOS, iOS) live in `apple/`, the Linux app (`herder-gtk`, GTK 4 and libadwaita)
in `linux/`; hub manifests in `deploy/`.

## Done

Done = the `ci` check is green and every review thread is resolved.

Run locally before pushing:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace   # or cargo test --workspace, without cargo-nextest
cargo test --workspace --doc
```

## Code rules

- No `#[allow(...)]` to silence clippy without a comment explaining why.
- No `unwrap()` / `expect()` in non-test code, unless a comment proves it cannot fail.
- `unsafe_code` is forbidden workspace-wide. Overriding it in a crate needs its own todo.
- New dependencies go in `[workspace.dependencies]`; crates use `dep.workspace = true`.
- Every crate inherits `[lints] workspace = true`.

## Apps

- A change to the apps' screens covers Mac, iPhone, Linux and the web app (`crates/herder-web`).
  If the Linux part can't land in the same PR, the PR says so and sets the screen's entry in
  `docs/screens.toml` to `linux = { todo = "P<n>.<m>" }`, with a Basecamp todo for it. If the
  web part can't, likewise `web = { todo = "P<n>.<m>" }`, with a GitHub issue for it.
- `docs/screens.toml` lists every screen, page, sheet and card, with the Swift view and the
  Linux and web items that build it. Each carries a `// screen: <id>` comment on the line above
  it. A new screen adds its entry and its tags; `scripts/screens.py` (in `ci`) checks they agree.
- A UI PR shows screenshots of both: the Mac or iPhone, and Linux.
- Run `scripts/screens.py --todos` (needs the `basecamp` and `gh` CLIs) to find screens whose
  todo is done but still say `todo`.

## Tests

- Use the fake adapter and recorded fixtures.
- Never call a real provider (Claude, Codex, Cursor, ...) in CI or in tests.
- Every change that adds behaviour adds a test that fails without it.

## Product rules (never break)

- Never read, store, copy or relay provider login tokens (Claude, Gemini, or any other).
  herder only drives the unmodified vendor CLI, under a per-account config dir. A login
  account's CLI holds its own login there. An endpoint account's CLI is pointed at an API
  server (a CLIProxyAPI, a local model server) that holds the provider credentials outside
  herder; herder keeps only that server's client key, and never sends it to clients.
- Terminals are owner-only: only users with the owner role on that daemon can open, attach to
  or see one. Members can drive sessions but never get a shell.
- Failover is reactive-only; it rotates across the provider's available accounts. Never switch
  accounts pre-emptively.
- A release never cuts off machines or apps on an older release. Peers check
  `PROTOCOL_VERSION` (apps and daemon) and `REPLICATION_VERSION` (daemon and hub) for
  equality, so bumping either one disconnects every peer that hasn't updated. Treat the two
  numbers like a semver major version: grow the protocol compatibly instead. New fields get
  `#[serde(default)]`, and the newer side keeps serving what older peers send and expect.
  Bump a version only for a change that cannot be made compatible, in its own `[CONTRACT]`
  work item that the owner approves, and note the bump in the release notes.

## Engineering principles

- Build the simplest implementation that fully meets the current requirements.
- No speculative abstractions, configuration or indirection.
- No backward-compatibility shims. herder is pre-1.0: remove obsolete paths. The exception is
  the wire between released peers, which stays compatible (see Product rules).
- Prefer well-maintained crates over reimplementing common functionality.
- Grow in layers: each change lands on a product that already works end to end.

## Brand

Write the name as lowercase `herder` in all user-facing text: CLI output, help text, UI,
docs, error messages. Rust identifiers and crate names follow Rust conventions.

## Commits

- Imperative subject line, under ~72 characters: `Add fake adapter replay`.
- Body explains why the change is needed, not what the diff already shows.
