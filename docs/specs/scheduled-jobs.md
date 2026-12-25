# P36 · Scheduled jobs

An owner schedules an agent to run a prompt on a project, once or on a cron schedule. The
hub keeps the schedules and the clock and sends each run to one of the owner's machines.
Runs survive restarts, catch up after downtime, and move to another machine when theirs
sleeps or runs out of accounts. An agent in a run can send work to a machine that has what
the work needs, for example a Mac for the Apple apps, without anyone pairing machines.

The first job this is built for: every night, find improvements and fixes in herder and open
a PR for each one. Fixes to the Apple apps need a Mac, so they run as children on a Mac.

## Decisions

### A job

- A job is a **name, prompt, schedule and project**. It can also set a provider and model
  (both default to the project's) and `needs` (below).
- The schedule is a standard 5-field cron expression or a one-shot `at` time, with an IANA
  timezone stored on the job. The timezone defaults to the creator's.
- **Daylight saving:** a job still runs once on the days the clocks change. A cron time in the
  hour they skip fires right after the change, one run for all such times; one in the hour they
  repeat fires only the first time. A job that fires in every hour, such as one
  with `*` as its hour field, follows real time instead.
- Each run is a **new session** on a fresh worktree from the project's default branch. The
  agent decides what to do. It may open PRs freely and follows AGENTS.md: one issue, one
  branch, one PR.
- Runs use **full permission** (bypass) by default. Each machine caps this (below).
  Branch protection on `main` is the backstop: nothing merges without CI and review.

### Reliability

- The schedules live in the hub's store, and the hub keeps the clock. Restarting a machine
  or the hub loses no schedule.
- **Catch-up:** fires missed while the hub was down collapse into **one** run.
- **No overlap:** a fire while the job's previous run is still active is skipped and
  recorded as skipped.
- **Waiting:** a run that no machine can take waits for one. If none takes it before the
  job's deadline (default **12 hours**), it is recorded as missed.
- **Leases:** a machine holds a lease on each run it takes and renews it over its hub
  connection. When a machine sleeps or disconnects and its lease expires, another eligible
  machine takes the run over and continues in the same project from the run's last pushed
  checkpoint.
- **Accounts:** a run fails over across its machine's accounts as sessions do today:
  reactively, only on a real limit. When the machine has no account left, it releases the
  run and the hub gives it to another eligible machine. Failover never happens
  pre-emptively.

### The hub sends work to machines

This **reverses** the earlier rule that a hub never drives a host
([remote-children.md](../remote-children.md) decision 1). The owner decided that the hub
may hand out work freely. Two guardrails remain:

- The hub sends work only to hosts **owned by the hub's owner**. Another person's host
  linked to the same hub is never driven.
- The hub sends work only while its **Scheduled jobs** integration is on, and only to
  machines their owner **marked 24/7**. The integration is **off by default**, and every
  machine starts unmarked, so a machine that must never run scheduled work, such as a work
  laptop, is simply never marked (decided in P39.13, below; this replaced P36.11's machines
  ticked in the integration, which had replaced the per-machine Run work from hub switch).

The hub sends work over each host's existing outbound hub connection. Nothing new listens
on a host, and laptops behind NAT work as they do today. The hub still runs no sessions.

### Machines: no configuration beyond a permission cap

- Every host reports its facts to the hub on its own: OS, architecture, whether Xcode is
  installed, its providers and accounts with their headroom, and the projects it has
  cloned.
- The owner sets two things per machine, on its page: the **24/7 mark**, off by default,
  and the **highest permission mode** for hub work, which defaults to full (P39.13).
- Jobs and agents never name a machine. They say what they need: `needs` is a list of
  facts, for now `macos`, `linux` and `xcode`. The project and provider are always needed.
- **Placement:** the hub picks any eligible machine that is connected, is marked 24/7, has
  the project, meets the `needs`, and has a usable account
  for the provider.
  Among those it prefers the most account headroom, then the fewest running sessions.

### Agents place their own work

- A run is a coordinator. When its findings call for another machine, the agent calls
  `spawn` with `needs`, e.g. `{ "needs": ["macos"] }`. The hub places the child exactly as
  it places a run, and the child is a session on that machine.
- The child starts from a checkpoint of the parent's worktree, pushed to `origin` at the
  spawn. It uses the target machine's accounts.
- `send`, `status`, `wait_for`, `answer` and `escalate` work on such a child as on a local
  one. The hub carries the commands and the child's reports between the two machines.
- This replaces the peer pairing in [remote-children.md](../remote-children.md):
  `herder pair --peer` and `herder peer` are not built.

### Creating and seeing jobs

- Owners create, edit, pause, resume, run now and delete jobs from:
  - the CLI: `herder schedule add|list|show|edit|pause|resume|run|rm`
  - agents: the `schedule` task tool
  - the Mac, iPhone and Linux apps
- Like Claude's scheduled tasks, the apps show a **Jobs** list, on the Scheduled jobs
  integration's page (P36.11). A job's page shows its
  schedule, its next run and its **run history**. Each run shows when it fired, the
  machine, its outcome (running, done, failed, skipped, missed) and the PRs it opened, and
  opens the run's session.
- Scheduling needs a hub. A single machine with no hub can run one on the same machine
  with **Run a Hub on This Machine**.

### Defaults set while writing the spec

The owner has not reviewed these yet. Change them here before they are built:

- Only owners create and change jobs. Members can see them.
- A missed run's deadline is 12 hours, and each job can change it.
- `needs` starts with `macos`, `linux` and `xcode` only.
- Run history is kept as long as the job exists.

### Decided in P36.1

- Jobs and runs live in the hub's own database (`db/hub.db`, `herder-daemon`'s
  `hub::store`), the tables `schedules` and `schedule_runs`, not in a host's `herder-store`.
- Run work from hub and the permission cap are the host's own config (`daemon.toml`, built
  in P36.2). The hub keeps neither: the host reports both in its facts (`run_hub_work`,
  `max_permission` on `HostFacts`), with its owners' person ids, every time it connects.
  P36.11 replaced Run work from hub with the hub's Scheduled jobs integration and dropped
  `run_hub_work`.
- Pause and resume are one command, `pause_schedule` with `paused`. `edit_schedule`
  replaces the whole job spec, as `put_bot` does.
- The work messages are `offer_run`, `accept_run`/`decline_run`, `run_lease` (answering
  accept and `renew_run_lease`), `run_withdrawn`, `run_update` (started, done, failed) and
  `release_run` (no account, stopping) with the checkpoint branch. A takeover is an
  `offer_run` carrying that `checkpoint`.
- `Need` (`macos`, `linux`, `xcode`) is shared with `spawn`'s `needs` (P36.4).

### Decided in P36.2

- A host's switch and cap are the `[hub_work]` table of its `daemon.toml`: `run` (default
  `true`) and `max_permission` (default `"full_access"`). P36.11 dropped `run`. It is a table of its own, not keys
  of `[hub]`, so linking or unlinking a hub never rewrites it.
- The hub's clock ticks every second and on every change. A job's last fire is its latest
  run's `fired_at`; a catch-up run carries the latest missed cron time. Resuming a job, or
  editing its cron expression, catches up nothing before that moment. That moment is kept in
  memory only, so a hub restarted after a resume may catch up one fire from the pause.
- A run's deadline counts from its `fired_at`.
- An offer unanswered in 10 seconds, or declined, goes to another host; the host passed over
  is not offered that run again for a minute. A lease lasts 5 minutes and hosts renew every
  minute. P36.6 replaced what a run whose lease runs out, or that is released, does (below).
- A host runs a job's session as its first owner, titled with the job's name. The run is
  `done` once the session's first turn ends idle, `failed` if it stops in error.
- `run_withdrawn` makes a host forget the run. A session it started carries on as any
  other session; one not started yet never starts. This matches `delete_schedule`, whose
  started runs carry on. P36.6 changed this: a withdrawn run's session stops (below).
- Placement counts a host's best usable account of the job's provider (any provider when the
  job names none). An account whose headroom is unknown counts as 0, so a host that knows it
  has room comes first; one at 0 is not usable.

### Decided in P36.6

- A run's checkpoint is one commit of its session's worktree as it is on disk (as a turn
  checkpoint is, `.env` and other secrets left out), force-pushed to `origin` as
  `refs/herder/runs/<run>` every minute while the work changed, and once more when the host
  releases the run. It is a ref outside `refs/heads`, so it is no branch in anyone's list. A
  takeover offer's `checkpoint` is that ref; the hub offers it for every run another host
  held, as the name is the run's own, and the release's `checkpoint` only tells it one went.
- A takeover is a new session on the new host, its worktree on a fresh branch at the
  checkpoint's parent with the checkpoint's files as uncommitted changes, as a fork's is. Its
  prompt is the job's, followed by: "This run of the job started on another machine, which
  could not finish it. This worktree holds its work so far, from its last checkpoint: carry on
  from there." When no checkpoint can be fetched it starts afresh and says so.
- A run whose lease runs out goes back to pending, keeping the host that held it, and is
  offered as a takeover. The run's `message` notes each handover ("taken over from laptop: it
  stopped renewing its lease", "released by laptop: it ran out of accounts"), and a failure
  after them is added to the note. The run stays one entry in the job's history, `done` when
  its last host finishes it.
- The deadline still counts from `fired_at`: a run handed over that no host takes before it
  is `failed` ("no machine took it over before the job's deadline"), not `missed`, since it
  ran.
- A run never runs on two machines at once. A host stops a run's session (interrupts and
  archives it) when the hub withdraws the run, when the hub offers it a run it still has a
  session of, and on its own 30 seconds before its lease would run out unrenewed, by the wall
  clock, so a laptop waking from sleep stops it before it can reach the hub. A host
  reconnecting stops such runs before it sends anything. The hub refuses a renewal, and drops
  every report, from a host that no longer holds the run.
- A host is out of accounts when its run's turn hit a limit, reactive failover found no other
  account of the provider, and the session waits for a reset or its owner. The host then
  pushes the checkpoint, stops the session and releases the run (`no_account`). The hub gives
  that host no work until it next reports its facts, and a host reports an account that hit
  its limit with headroom 0 until it may be used again, so it gets work again once its
  accounts have room.
- Runs stay in a host's memory only. A host's restart closes the turns it cut short; it no
  longer renews their leases, so the runs move to other hosts.

### Decided in P36.8

- The `schedule` tool's commands reach the hub over the host's replication connection, as
  `schedule_command` for the person who prompted the session (`acts_for`), not over a
  client connection: a host's device is host-only on the hub and never an owner.
- The message carries only the seven schedule commands, in their own type, so the
  replication protocol still carries no client command or event in general.
- The hub takes it only from a host whose latest facts name an owner of the hub among the
  host's owners. It then authorizes the command by the person's role on the hub, as for
  their own client, and answers it as it would that client.

### Decided in P36.3

- The `schedule` tool takes one flat object with an `action` (`create`, `list`, `show`,
  `edit`, `pause`, `resume`, `run`, `delete`). `edit` changes only the fields given: the
  host reads the job and sends the whole of it with `edit_schedule`.
- A job an agent creates without a timezone gets the host's IANA timezone: the host does
  not know the creator's own. Without a project it gets the calling session's.
- The host authorizes the command by the user's role on the host first, as the `command`
  tool does, so a member's session is refused before anything reaches the hub. The hub
  then authorizes it again for the person.
- No hub, or a hub the host cannot reach now, fails the call as `unavailable`.

### Decided in P36.9

- Owners read and set a host's switch and cap from a client with `get_hub_work` and
  `set_hub_work`, answered with `hub_work` (`HubWorkSettings { run, max_permission }`).
  P36.11 dropped `run`: they carry the cap only.
  They are commands of their own, not keys of `get_settings`: they apply at once, and a hub,
  which takes no work, refuses them with `unsupported`. Members are refused.
- The host writes the change to its `daemon.toml` `[hub_work]` table and applies it at
  once: it sends its new facts to its hub straight away, so the hub places work by them from
  then on. A run it holds already carries on.

### Decided in P36.5

- `spawn` goes through the hub only when this machine lacks one of its `needs`; a child
  whose needs this machine meets runs here, as a child without `needs` does. The hub never
  places a child on its primary's own machine.
- The spawn checkpoint is `refs/herder/<primary>/spawn-<child>`, pushed on its own and
  waited for. It is not a turn checkpoint: it is never pruned, and a fork never restores it.
- The child's machine runs the child as its first owner, as it runs a job, and refuses it
  as `not_allowed` while Run work from hub is off (P36.11: the hub no longer sends it then,
  so the machine no longer checks). It uses the account of the provider that
  failover would pick (the most room), and the lower of the spawn's permission mode and its
  `[hub_work] max_permission`; the project's default permission mode does not apply.
- No machine for the child: `host_busy` (retry after 60 seconds) when a connected machine
  fits but has no account with room, or the one picked went away; `not_allowed`, naming the
  project, provider and needs, when none fits. A primary whose hub is out of reach gets
  `host_busy` for `spawn`, `send`, `answer` and `escalate`; one not linked to a hub gets
  `not_allowed`.
- `spawn` waits up to 5 minutes for the child to start, and the other tools up to a minute
  for the child's machine. A `spawn` sent again after a dropped connection starts no second
  child.
- The child's machine sends each child's updates one at a time, again every 10 seconds
  until acknowledged, so none is lost or reordered when either machine reconnects. It keeps
  them in memory: a restart of the child's machine drops those not acknowledged yet.
- What the primary's machine knows of a remote child is kept in memory. After a restart its
  journal's `child_spawned` names the child and its machine; until its next update the child
  shows `idle` once it reported, `running` before. `status` shows a child on an unreachable
  machine as last known, with no marker: the tool's output is unchanged.

### Decided in P36.11

The owner moved scheduled jobs into Integrations. This replaces the decisions that made Run
work from hub a per-machine switch, on by default (The hub sends work to machines, P36.1,
P36.2, P36.9 and P36.10).

- Integrations gains a **Scheduled jobs** row. It is **off by default**.
- Turning it on: the owner picks the **hub** that owns the jobs (preselected when there is
  only one), then ticks which of that hub's machines, owned by the hub's owners, run hub
  work. **Every machine starts unticked**, including machines linked later. The
  integration's page then holds everything: the jobs list, job pages with run history, New
  job, the machine checkboxes, and turning the integration off.
- While off, the hub fires nothing, ends nothing and places no run or `needs` child.
  `herder schedule`, the `schedule` task tool and the schedule commands are refused with
  `unsupported`, "Scheduled jobs is off on this hub: an owner turns it on in the herder app,
  under Integrations, and ticks the machines that run its jobs" (the tool reports it as
  `unavailable`). `spawn` with `needs` is refused `not_allowed` with that reason.
- The per-machine Run work from hub switch is gone: the `[hub_work] run` key of
  `daemon.toml` (a file that still has it no longer loads), `run_hub_work` on `HostFacts`,
  `run` on `HubWorkSettings` and the switch on the machine page. No compatibility shim.
- The **highest permission mode** for hub work stays per machine, on the machine's page and
  in its `[hub_work] max_permission`: the host enforces it, so it stays the host's config,
  and moving it would add a per-machine setting to the hub for no gain.
- The Jobs row moves off the hub's page into the integration; the old entry point goes.
- P39.13 replaced the ticked machines with each machine's 24/7 mark: what follows about
  ticking machines no longer holds.
- The enabled flag and the ticked machines live in the hub's store (`db/hub.db`, tables
  `scheduled_jobs` and `scheduled_jobs_hosts`). Owners change them; members read them.
  `get_scheduled_jobs` and `set_scheduled_jobs { enabled, hosts }` read and set them, each
  answered with `scheduled_jobs` (`ScheduledJobs { enabled, machines }`). `hosts` replaces
  the ticked machines; turning it off keeps them as sent.
- The machines listed to tick are those the hub knows are its owners': connected now with
  facts naming one of its owners, plus every ticked machine, each with its name, whether it
  is online and whether it is ticked. The hub keeps a host's owners in memory only, so after
  a hub restart a machine shows once it reconnects.
- Turning it on catches up no fire from while it was off, as resuming a job does: the store
  keeps when it came on, and fires before it are not caught up. Turning it off takes back
  runs offered and not taken; runs already taken carry on. Unticking a machine takes back
  its open offers only.

## Decided in P36.12

- Integrations' Scheduled jobs row lists the hubs this device owns or is a member of, so
  members find it too; Set up shows only to a hub's owner. With one hub it opens that hub's
  page, with several a list of them with how it stands on each.
- Turning it on: the hub picked, its page says what it does and shows Turn on. (Until
  P39.13 it also listed the hub's owners' machines to tick.)

### Decided in P39.13

The owner decided that which machines run the hub's work is a mark on each machine, not a
list in the Scheduled jobs integration: the personal agent (`personal-agent.md`) runs on the
same machines, and is a separate integration.

- Each machine has one global **24/7 mark**, off by default, set by its owners on its page,
  in its Hub work section next to the permission cap. It lives in the host's `daemon.toml`
  (`[hub_work] always_on`) and is reported in `HostFacts.always_on`, as `max_permission` is.
  `get_hub_work` and `set_hub_work` (`HubWorkSettings { max_permission, always_on }`) carry
  it.
- Scheduled runs and `spawn` with `needs` go only to connected machines marked 24/7 that the
  hub's owners own, and only while Scheduled jobs is on. Its on/off switch stays.
- Gone, with no shim: `scheduled_jobs_hosts` (dropped by a hub store migration),
  `set_scheduled_jobs`' `hosts`, `ScheduledJobs.machines`, `JobsMachine`, and the machine
  checkboxes on the integration's page. `set_scheduled_jobs { enabled }` and
  `ScheduledJobs { enabled }` remain. Unmarking a machine takes back its open offers; runs
  it took carry on.
- The refusal while off now reads "Scheduled jobs is off on this hub: an owner turns it on
  in the herder app, under Integrations, and marks the machines that run its jobs 24/7 on
  their pages".
- In the apps (P39.14), the integration's page lists the 24/7 machines it runs on, each opening
  its page, in place of the checkboxes; the mark is set in Hub work on a machine's page
  (`personal-agent.md`, Decided in P39.14).
- Placement is one function over a set of machines (`hub::schedules::Machines`): the same
  eligibility (person, needs, project, account) and ranking (headroom, then load) for every
  kind of work. Scheduled runs, `needs` children and personal agents use the hub owners'
  24/7 machines; Best machine and a personal agent's `start_session` use the 24/7 machines the
  person is an owner or member of, or, while none of those is marked, every connected
  machine they are on.

### Decided in P36.14

The owner decided that a scheduled job's runs stay out of the Sessions list: every run
showed as its own row titled after the job, which cluttered it.

- The apps (Mac, iPhone, Linux) and the TUI do not list a run's session in Sessions. It is
  reached from Integrations › Scheduled jobs › the job › its run history, which opens it.
- While a run's session needs its user (an open question or approval, `needs_you`), it is
  listed in Sessions until that is resolved.
- Children a run's session spawns follow it: listed under it while it is, hidden with it.
- A session knows its run: `session_created`, its `SessionHead` and the hub's
  `SessionSummary` carry `schedule_run` (`RunRef { schedule_id, run_id }`), set by the host
  that runs it, a takeover's session included. The host's `sessions` table keeps it in a
  column of its own; the hub keeps it in the summary it stores. A child of a run's session
  carries none, and neither does a fork of one: a fork is its user's own session.

### Decided in P36.15

- A run is listed while any session of its task tree needs the user (`needs_you`,
  `needs_login`, or an approval or question put to the user), not only the run's own session,
  so a question from one of its children is seen. Listed, it shows under its project with its
  children under it, as any task does, and its requests reach Needs you.
- A run left out of the lists counts nowhere: not in its project's waiting and running
  counts, nor in Bots.
- The TUI has no job pages, so there a run is seen only while it needs you; the apps' run
  history opens it at any time.

## Contract changes

| Contract | Change |
| --- | --- |
| `herder-store` | Schedules and runs in the hub's store. A host's Run work from hub switch and permission cap. Sessions whose parent is on another host. |
| `herder-protocol` | Schedule commands and events. Host facts reported to the hub. Hub-to-host work messages: offer a run or child, lease renewal, release, takeover. Task commands and child reports carried through the hub. `parent_host` on `session_created`, `host_id` on `child_spawned`. |
| `herder-protocol` (P36.8) | `schedule_command` from a host to its hub, for a person: one of the seven schedule commands, answered with `schedule_command_result`. The hub takes it only from a host whose facts name one of its owners, and authorizes it by the person's role on the hub. |
| `herder-protocol` (P36.9) | `get_hub_work` and `set_hub_work`, owners only, answered with `hub_work`: a host's Run work from hub and permission cap, written to its `daemon.toml` and sent to its hub at once. |
| `herder-protocol`, hub store (P36.11) | `get_scheduled_jobs` and `set_scheduled_jobs`, answered with `scheduled_jobs`: the hub's Scheduled jobs integration, kept in its store. `run_hub_work` and `HubWorkSettings.run` removed. |
| `herder-protocol`, hub store (P39.13) | `always_on` on `HostFacts` and `HubWorkSettings` (`[hub_work] always_on`); `hosts` of `set_scheduled_jobs`, `ScheduledJobs.machines`, `JobsMachine` and the `scheduled_jobs_hosts` table removed. |
| `herder-protocol`, `herder-store` (P36.14) | `schedule_run` on `session_created`, `SessionHead` and `SessionSummary`, and a `schedule_run` column on the host's `sessions`: the scheduled run whose session it is. |
| `herder-tasktools` | The `schedule` tool. `needs` on `spawn`. |

## Layers

Parent issue: [#1161](https://github.com/herder-sh/herder/issues/1161).

Each layer lands on a product that already works end to end.

1. **[P36.1](https://github.com/herder-sh/herder/issues/1162) [CONTRACT] Schedules and hub work in the store and protocol.**
2. **[P36.2](https://github.com/herder-sh/herder/issues/1163) The hub runs scheduled jobs.** The clock, catch-up, no overlap, deadlines,
   placement on one machine, host facts, the switch and the permission cap in host config,
   and the `herder schedule` CLI.
3. **[P36.8](https://github.com/herder-sh/herder/issues/1180) [CONTRACT] Hosts carry schedule commands for a person.**
   A host's device is never an owner on the hub, so a session cannot change jobs as a
   client. The host carries each schedule command over its replication connection for the
   person who prompted the session.
4. **[P36.3](https://github.com/herder-sh/herder/issues/1164) Agents schedule jobs.** The `schedule` task tool.
5. **[P36.4](https://github.com/herder-sh/herder/issues/1165) [CONTRACT] Children on other machines in the store and protocol.**
6. **[P36.5](https://github.com/herder-sh/herder/issues/1166) `spawn` with `needs`.** The hub places children on matching machines. All the
   task tools work on them.
7. **[P36.6](https://github.com/herder-sh/herder/issues/1167) Leases: takeover and release.** Takeover when a machine sleeps, release when it
   runs out of accounts.
8. **[P36.7](https://github.com/herder-sh/herder/issues/1168) Jobs in the apps.** The Jobs list and job page with run history on Mac, iPhone
   and Linux.
9. **[P36.9](https://github.com/herder-sh/herder/issues/1189) [CONTRACT] Owners read and set a machine's hub work settings.**
10. **[P36.10](https://github.com/herder-sh/herder/issues/1191) A machine's hub work settings in the apps.** Run work from hub and the
    permission cap on a machine's page, on Mac, iPhone and Linux.

11. **[P36.11](https://github.com/herder-sh/herder/issues/1200) [CONTRACT] Scheduled jobs is a hub integration, off by default.** The hub
    keeps whether it is on and the machines ticked to run its work, and fires and places
    nothing while it is off. The per-machine switch is removed.
12. **[P36.12](https://github.com/herder-sh/herder/issues/1201) Scheduled jobs in Integrations.** The Integrations row, turning it on (pick
    the hub, tick machines) and its page with the jobs and the machines, on Mac, iPhone and
    Linux. The Jobs row on the hub's page goes.

13. **[P36.14](https://github.com/herder-sh/herder/issues/1277) [CONTRACT] A session knows the scheduled run that started it.**
14. **[P36.15](https://github.com/herder-sh/herder/issues/1278) Scheduled runs only in their job.** Sessions in the apps and the TUI
    leave out a run's session unless it needs you.
15. **[P39.13](https://github.com/herder-sh/herder/issues/1311) [CONTRACT] A 24/7 mark on machines.** Scheduled jobs runs on the
    machines marked 24/7 instead of machines ticked in the integration
    ([personal-agent.md](personal-agent.md)).

A machine's permission cap is set on its page in the apps, or in its `daemon.toml`.

## Done when

- [ ] A job created from the CLI, from an agent and from an app runs on schedule on an
      eligible machine, and the run's session and outcome show in the job's history.
- [ ] Restarting the hub loses no schedule, and a hub that was down for several fires
      starts exactly one catch-up run.
- [ ] A fire during an active run is recorded as skipped, and a run that no machine takes
      before its deadline is recorded as missed.
- [ ] A machine not marked 24/7, or owned by someone else, never gets work, and while the
      integration is off nothing fires.
- [ ] A run whose machine disconnects is taken over by another machine. A run whose
      machine runs out of accounts is released and finishes elsewhere.
- [ ] A run on a Linux machine spawns a child with `needs: ["macos"]`. The child runs on a
      Mac, and the parent gets its reports and can `send`, `answer` and `wait_for` it.
- [ ] All of this is tested with two or more daemons, a hub and the fake adapter, with no
      real provider.
