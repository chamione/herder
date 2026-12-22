# P41 · Skills on the hub

A skill added on any machine reaches every machine linked to the same hub. The hub stores the
skill library itself, in its own store, with no git repository or other extra dependency.
Turning a skill on or off applies on every machine.

Today each daemon keeps its own library at `<data_dir>/skills`, a git checkout. The only way to
share it is `set_skills_repo`, which points every machine at the same remote. A machine that
never set a repository keeps its skills to itself: a skill added there is missing from every
other machine and from the hub's own sessions.

## Decisions

### Where skills live

- **The hub holds the library** of every machine linked to it: one row per skill in the hub
  store, with the skill's files (path, bytes, executable bit), whether it is enabled, and when
  it last changed. The size limits stay the same (`MAX_SKILL_BYTES` per skill, valid names
  only).
- **Hub-wide enable.** Whether a skill is enabled is stored on the hub and applies on every
  machine. `skills.json` (the per-machine disabled list) goes away on linked machines.
- **No git.** `set_skills_repo` and `pull_skills`, along with the `repo`, `head`, `last_pull`
  and `pull_error` fields of `SkillsStatus`, are removed, and the code behind them goes too
  (herder is pre-1.0, so no compatibility shims). `import_skill` still copies a skill folder
  out of a git repository. That clone happens once on the daemon the command was sent to; the
  result is written like `put_skill`.
- **A machine with no hub** keeps a local library: plain folders in `<data_dir>/skills`, with
  no git, and its disabled list in `skills.json`, as before.

### How machines get the skills

- The hub sends the whole library to a host right after the replication hello and again
  whenever it changes, as with `ProviderLogins`. The host writes it into `<data_dir>/skills`:
  it adds and replaces changed skills, removes those the hub no longer has, and relinks the
  enabled ones into `skill-links`. Delivery to each CLI (the table in `skills/mod.rs`) does
  not change.
- Until a newly linked host hears from the hub, it keeps the copy it already has. If the hub
  is unreachable, the host keeps serving its last copy.
- **First link uploads.** When a host links to a hub, it sends up every local skill the hub
  doesn't have yet, so skills made before linking, like this machine's `grilling`, are not
  lost. When both have a skill with the same name, the hub's copy wins.

### Writing

- The hub handles `put_skill`, `delete_skill`, `import_skill` and `set_skill_enabled` from its
  own clients (the apps and the web app talk to the hub directly) and applies them to its own
  daemon's sessions.
- A linked host that gets one of these commands forwards it to the hub over its replication
  connection and answers the client once the hub has applied it. The new library then comes
  back down to every host, the forwarding one included. If the hub is unreachable, the write
  fails with `unavailable` (an `ErrorCode` P41.1 adds) and nothing changes, as with secrets.
- `SkillsStatus` says whether the library is the hub's or this machine's own, so the apps can
  show "Synced through your hub" and drop the repository and pull controls.

## Work items

| Item | Scope |
| --- | --- |
| [P41.1 · [CONTRACT] Skills on the hub](https://github.com/herder-sh/herder/issues/1314) | Protocol: the hub-to-host library message, host-to-hub skill writes and their answers, new `SkillsStatus` fields, removal of `set_skills_repo`/`pull_skills` and the git fields. Hub store: the skills table. Removes the daemon's git library code and the apps' repository and pull controls. |
| [P41.2 · Hub holds and syncs skills](https://github.com/herder-sh/herder/issues/1315) | The hub stores skills and serves skill commands. Hosts mirror the hub's library, forward writes to it, and upload their local skills on first link. Hub sessions load the hub's skills. Tests: a skill put on one host shows up on a second host and on the hub, and a skill disabled on the hub stays disabled on every host. |

## Done when

- A skill added from any app on any machine is loaded by the CLIs of every other linked
  machine and of the hub, with no git remote set up.
- Turning a skill off on one machine turns it off on all of them.
- A machine's skills from before it linked to the hub end up on the hub.
- Every machine keeps its skills while the hub is down; writes fail cleanly until it is back.
