# P42 · Basecamp and Jira tasks

Work comes from the trackers people already use. A person sees every Basecamp to-do and Jira
issue assigned to them in one **Tasks** screen and starts a session on one with a click.
Tasks handed to the agent, assigned to a "herder" person in Basecamp or matched by a project's
JQL in Jira, start on their own. herder posts the session link when a task starts, and the PR
link and a summary when it ends, then hands the task back to whoever created it.

Each herder project can take its work from Basecamp, from Jira, or from both.

## Decisions

### Trackers and connections

- Basecamp (API version 4) and Jira **Cloud** land together. Jira Server and Data Center are
  not supported.
- Both trackers are **hub integrations**, as Scheduled jobs is (P36.11): a **Basecamp** row
  and a **Jira** row in Integrations, off by default. Turning one on picks the hub. Its tasks
  run on the hub's owners' machines marked 24/7 (P39.13; decided in P42.1, below).
- There are two kinds of connection, both kept on the hub as hub secrets:
  - **Your connection.** Each herder person connects their own Basecamp or Jira account. It
    lists the tasks assigned to them and posts back on tasks they start in projects that have
    no project connection.
  - **Project connection.** An owner connects a dedicated **herder** account once for each
    tracker. It may be a paid seat. It finds and runs agent tasks, and it posts every comment
    on linked projects, so the posts come from "herder" and not from a person.
- Both trackers connect with **OAuth 2**: Basecamp through 37signals Launchpad, Jira through
  Atlassian OAuth 2.0 (3LO). The hub receives the callback and refreshes the tokens. A Jira
  **API token** with its email is also accepted for the project connection, since it does not
  expire.
- Clients never see a tracker token. Only the hub uses them.

### Sources

- A herder project has a list of **sources**. Each source is `{tracker, tracker project,
  optional filter}`. For Basecamp the filter is one to-do list. For Jira it is a JQL query.
- One herder project may have several sources. A tracker project feeds **one** herder project
  only.
- That is the whole configuration: there are no rules, field mappings or status mappings.

### What a task is for

- **Assigned to me:** every open task assigned to you, across all your tracker projects,
  linked or not. These start only when you click **Start**.
- **For the agent:** these start on their own (below).
  - **Basecamp:** a to-do in a source's project (and its list, if one is set) assigned to the
    project connection's person.
  - **Jira:** an issue in the source's project matched by its JQL. The default is
    `labels = herder OR assignee = currentUser()`, where `currentUser()` is the project
    connection's account.

### Finding work

- The hub **polls** each enabled tracker every **60 seconds**. There are no webhooks: they
  would need the hub reachable from the internet and a registration for each project, and
  polling needs neither.
- A poll that fails, for example because a token expired or the tracker returned an error,
  marks the integration's status with the error and is retried on the next poll. It never
  stops a running task.

### Running a task

- Every task becomes a **hub work run** (P36), placed, leased, taken over and failed over as
  job runs are. A task run belongs to no job: the run says which task it is for (tracker, task
  id, URL) and is shown on the task, not in a job's history.
- **Auto pickup:** each new agent task in a source becomes a run in that source's herder
  project. Each project sets:
  - **At once:** how many of its agent tasks may run at the same time. The default is **2**,
    and further tasks wait as queued.
  - **Provider, model and account:** the project's defaults unless set.
  - **Permission mode:** the default is full. Each machine's `max_permission` still caps it.
- **Start by hand:** **Start** on a task makes a run the same way, acting for the person who
  clicked it. For a task in a tracker project no herder project is linked to, Start first asks
  for the herder project.
  - Hand starts do not count toward **At once**.
  - Start runs a task again even if herder ran it before.
- Agent tasks run acting for the owner who made the project connection.

### The prompt

- The session's first prompt comes from a template. herder ships a default, and each project
  may replace it with its own text.
- The placeholders are `{title}`, `{url}`, `{description}`, `{comments}`, `{attachments}` and
  `{tracker}`. They are replaced as plain text: there are no conditionals and no template
  language. `{attachments}` lists each attachment's name and URL.
- The default says: this is a `{tracker}` task at `{url}`; do it, open a PR for it following
  the repository's AGENTS.md, and finish with a short summary, which is posted on the task.

### Writing back

- **When a run starts**, herder comments on the task with the session's link.
- **When it ends with a PR**, herder comments with the PR's link and the session's final
  message as the summary. It then **hands the task back** to whoever created it:
  - **Basecamp:** it assigns the to-do to its creator in place of the herder person.
  - **Jira:** it assigns the issue to its reporter and removes the `herder` label if the issue
    has it.
- **Who posts:** the project connection on linked projects, and the person's own connection
  on tasks started by hand in tracker projects with no project connection.
- herder never completes, closes or moves a task's status. People do that once the work is
  reviewed.

### No double pickup, failures and changes

- The hub records every task it has picked up, by tracker and task id. Auto pickup never takes
  the same task twice, even after it is handed back and assigned to herder again. To have the
  agent try again, a person clicks **Start**.
- **Failure:** a run that fails, or ends without a PR, is retried **once** as a new run. If the
  retry also fails, herder comments with the reason and the session link, and hands the task
  back as above.
- **Changes during a run:** a task completed, deleted or reassigned in the tracker while its
  run is going keeps running. The Tasks screen shows "Closed in tracker" on it, and herder
  posts nothing more to the task.
- **Questions:** an agent's questions and approvals go to **Needs you**, as for any session.
  Replying through task comments is not part of P42.

### Where people see it

- A top-level **Tasks** screen has two sections, **Assigned to me** and **For the agent**,
  each grouped by herder project, with unlinked tracker projects last.
  - Each task shows its tracker, title and state: new, queued, running (with the session's
    link), PR open (with the PR's link), failed, or closed in tracker.
  - **Start** sits on tasks that are not running.
- A project shows a small count of its open agent tasks, which opens Tasks filtered to that
  project.
- The **Basecamp** and **Jira** integration pages hold your connection, the project
  connection and turning the integration off. A project's settings hold
  its sources, its template, **At once**, provider, model, account and permission mode.
- These screens come to the Mac, iPhone and Linux apps. On the web they are `todo` until P40
  picks them up. The TUI does not get them in P42.

### Defaults set while writing the spec

The owner has not reviewed these yet. Change them here before they are built:

- **OAuth apps:** each hub's owner registers their own Basecamp and Atlassian OAuth app, with
  the hub's public address as its callback, and stores the client id and secret as hub secrets.
  herder ships no shared OAuth app, because that would need a client secret shared by every
  hub. The integration page walks the owner through it. A hub with no public address can still
  use a Jira API token for the project connection, but cannot connect Basecamp.
- Only owners turn the integrations on, make project connections and edit sources. Members
  connect their own accounts, see their own tasks and start them.
- Members see **For the agent** for the projects they can see.
- The task record is kept as long as the source exists.

### Decided in P42.1

- **Machines.** No integration ticks machines any more. P39.13 decided that the machines
  that run the hub's work carry a 24/7 mark of their own (`scheduled-jobs.md`, Decided in
  P39.13). Task runs are hub work runs, so they go to the hub's owners' connected machines
  marked 24/7, placed as scheduled runs are. This replaced the machines ticked in each
  integration, which Trackers and connections and Where people see it first had. Turning an
  integration on only turns it on, and its page has no machine checkboxes.
- The types are in `herder-protocol` (`trackers.rs`): `Tracker` (`basecamp`, `jira`),
  `TrackerIntegration`, `TrackerConnection` (method, account name, site, who connected it,
  when, and an `error` once it needs connecting again; never a token), `ConnectionScope`
  (`yours`, `project`), `TrackerAuth`, `TrackerProject` and `TrackerList`, `TaskSource`,
  `ProjectTaskSettings`, `TrackerTask` with `TaskSection` and `TaskState`, `TaskRef` and
  `RunFor`. The default template, `DEFAULT_TASK_TEMPLATE`, and the default JQL,
  `DEFAULT_JIRA_JQL`, are constants there, so the apps show the same text the hub uses.
- The commands, answered with the result in brackets:
  - `get_tracker_integration` and `set_tracker_integration { enabled }`
    (`tracker_integration`). Each tracker is its own integration, with its own switch, apart
    from Scheduled jobs.
  - `connect_tracker { tracker, scope, auth }`. OAuth is answered with `tracker_authorize { url }`,
    and the hub makes the connection when it receives the callback. An API token is answered
    with `tracker_integration`.
  - `disconnect_tracker { tracker, scope }` (`tracker_integration`).
  - `list_tracker_projects` (`tracker_projects`). It lists projects through the project
    connection, with each Basecamp project's to-do lists. The source picker uses it.
  - `get_task_settings` and `set_task_settings` (`task_settings`). A project never set
    answers with its defaults.
  - `list_tasks` (`tasks`) and `start_task { tracker, task_id, project_id? }` (`task`).
- A Jira API token never travels in a tracker command. The owner first puts it on the hub as
  a hub secret, and `connect_tracker` names that secret (`api_token { site, email, secret }`).
- Owners only: `set_tracker_integration`, `list_tracker_projects`, `set_task_settings`, and
  `connect_tracker`/`disconnect_tracker` with `scope: project`. Members may do the rest, their
  own connection included.
- There is no pushed `tasks` message. Clients ask with `list_tasks` again.
- A run's job or task is `RunFor`, flattened into `ScheduleRun` and `RunOffer`. A job's run
  keeps its `schedule_id` on the wire unchanged, and a task's run carries
  `task { tracker, task_id, url }` instead. Task ids are a Basecamp to-do's id or a Jira
  issue's key.
- `RunOffer` gains `account_id` (the project's account) and `person` (who the run acts for).
  The host already uses `account_id`. Using `person` is P42.5's job: until then the host
  runs every run as its first owner.
- A task run's session carries no `schedule_run` (`RunRef` stays a job's), so it is listed in
  Sessions like any other session. Job runs stay hidden as P36.14 decided.
- `RunUpdate` is unchanged. The hub reads a task run's PR and final message from the session
  it replicates.
- Hub store (`db/hub.db`):
  - `schedule_runs` is rebuilt so `schedule_id` is optional. It gains `tracker`, `task_id`
    and `task_url`, and exactly one of the job and the task is set.
  - `tracker_integrations` holds each integration that is on.
  - `tracker_connections` holds connections. A person's own is keyed by the person, and each
    tracker has at most one project connection, whose `person_id` is the owner who made it
    and whom agent tasks act for. Its `secret` names the hub secret holding the tokens.
  - `task_settings` and `task_sources` hold each project's settings and sources. A tracker
    project is a source's key, so it feeds one herder project; setting a source another
    project has is refused with `conflict`.
  - `picked_tasks` is the no-double-pickup record. Dropping a source deletes its records.
  - `task_runs` holds each task run's project, title, filled-in prompt, provider, model,
    account, permission, person, whether it was started by hand, the run it retries, and its
    PR.
- A failed poll's error is kept in memory and shown as the integration's `error`. A
  connection's `error` is kept in the store.

### Decided in P42.2

- **Where the secrets live.** Everything the hub signs in to trackers with is a hub secret in
  the `trackers` secret set. No host can be granted that set (`grant_secret_set` refuses it,
  and a host's fetch never resolves a secret in it), so no value in it leaves the hub.
- **The owner's OAuth apps.** The owner puts each app's client id and secret in the `trackers`
  set as `BASECAMP_CLIENT_ID` and `BASECAMP_CLIENT_SECRET` (a 37signals Launchpad app), and
  `JIRA_CLIENT_ID` and `JIRA_CLIENT_SECRET` (an Atlassian OAuth 2.0 (3LO) app with the Jira
  API's `read:jira-work`, `write:jira-work` and `read:jira-user` scopes). Both apps register
  one callback: the hub's public address followed by `/trackers/callback`, such as
  `https://hub.example.com/trackers/callback`. Without the app, `connect_tracker` with OAuth
  is refused with `unsupported`, naming these secrets.
- **The public address** is the web artifacts' public URL, and the hub serves the callback on
  that listener. OAuth is refused with `unsupported` while web artifacts are off.
- **Authorize.** The hub makes a random `state` for each `connect_tracker`, bound to the
  tracker, the scope and the person who asked. It is kept in memory, is good for 10 minutes
  and is used once; a hub restart forgets it. The callback needs no signed-in browser: the
  state says whose connection it is. The browser shows a page that says it is connected, or
  why not.
- **What a connection records.** For Basecamp: the first Basecamp 4 (`bc3`) account of the
  login, its name as the site, and the person `my/profile.json` names. For Jira: the first
  site `accessible-resources` lists, its host as the site, and the account `myself` names.
- **Tokens.** The hub writes each connection's tokens as one secret it names itself:
  `<TRACKER>_PROJECT_TOKENS` for the project connection, and `<TRACKER>_TOKENS_<hash>` for a
  person's own, the hash being the first 8 bytes of the SHA-256 of their person id. The secret
  also holds the Basecamp account id or the Jira cloud id. A project connection replaced by
  another owner's deletes the old tokens.
- **A Jira API token** is checked with Jira's `myself` before the connection is recorded, and
  refused with `bad_request` if Jira does not accept it. The token then **moves** into the
  connection's secret in the `trackers` set, and the secret the owner named is deleted, so the
  token is in no set a host could be granted.
- **Refresh.** `Trackers::credential(tracker, scope, person)` in
  `herder-daemon/src/trackers/auth.rs` is how the hub gets a working credential. It refreshes
  an access token that expires within 5 minutes; one refresh runs at a time, since Atlassian
  rotates refresh tokens. Only a refusal from the tracker (a 4xx answer) marks the
  connection's `error`. A tracker that cannot be reached, or answers 5xx, fails that call and
  is tried again next time. A connection with an `error` is not tried again until it is
  connected anew.
- **Disconnect** deletes the connection and its tokens' secret, API tokens included.

### Decided in P42.5

- **The poll.** Every 60 seconds the hub lists the agent's open tasks in each source of each
  tracker that is on and has a project connection: Basecamp's to-dos assigned to the project
  connection's person in the source's project and list, Jira's issues the source's JQL
  matches whose status is not in the Done category. Each new one is recorded in
  `picked_tasks` at once. A source whose listing fails sets the integration's `error`, kept
  in memory, until a poll lists every source; the other sources are still picked up from.
- **The queue.** A picked-up task with no run is queued. `picked_tasks` is the queue, oldest
  first, so a restart loses none. A project's running agent tasks are its picked-up tasks
  whose latest run is pending or running and not started by hand. While there are fewer than
  **At once**, the oldest queued task's details are read and its run is made. A queued task
  that left the agent's tasks before its turn, or that the tracker no longer has, gets a
  `skipped` run noting it was closed in tracker, and never runs.
- **Task runs and the clock.** A task's run has no deadline: it waits for a machine, and the
  task shows queued. It is offered while its tracker's integration is on, whatever Scheduled
  jobs' switch says, and a host that stops renewing its lease loses it to a takeover, as for
  a job. Placement is a job's (`Machines::AlwaysOn`), and the machine must also have the
  person the run acts for on it.
- **Acting for `person`.** A host runs an offer that names a `person` as that person, who
  must be an owner or member of the host (otherwise it declines), authorized by their role
  as a placed session is. Job runs, which name none, still run as the host's first owner.
- **The prompt.** `{tracker}` is `Basecamp` or `Jira`; `{comments}` is each comment as
  `author: text`, blank lines apart; `{attachments}` is a `- name: url` line each;
  `{description}`, `{comments}` and `{attachments}` are `None.` when empty. Placeholders are
  replaced in one pass, so text inside a value is never replaced again, and any other
  `{...}` stays as written.
- **The outcome.** When a task's run ends, the hub waits up to 60 seconds for the host to
  replicate the session at rest. The pull request is the session's latest tracked one, else
  the last pull request address in its final message; the summary is the final assistant
  message. A run is a success when it is `done` with a pull request, which is kept in
  `task_runs.pr_url`.
- **The comments** come from the project connection: "herder started working on this task:
  <link>" (or "herder is trying this task again: <link>" for the retry), "herder opened a pull
  request for this task: <url>" with "Summary:" and the final message, and "herder could not
  finish this task: <why>. The session: <link>" with the agent's last message. The session
  link is `herder://session?host=<host>&session=<session>`, which opens the herder app. A
  takeover posts no second start comment; the hub keeps which runs it commented on in
  memory, so a takeover after the hub restarted may post one.
- **The retry** is a new run with `retry_of` set, the same prompt and settings, made as soon
  as the first ends; it counts toward **At once**. The first failure posts nothing.
- **Closed in tracker.** A picked-up task whose run is queued or going and that a successful
  poll of its source no longer lists is closed in tracker: completed, deleted, reassigned or,
  in Jira, no longer matched by the JQL. When a run ends, the hub also lists its source again
  before writing back; a tracker it cannot reach closes nothing. A run that ends on a task
  closed in tracker is not retried, posts nothing and hands nothing back; its `message` ends
  with "closed in tracker", so Tasks still shows it so after a restart.
- **While an integration is off** its queue does not move, its pending runs are not offered,
  and the end of a run that was going posts nothing.
- **Commands.** `get_tracker_integration` and `set_tracker_integration` stay P42.2's; their
  answer carries the latest poll's `error` while the integration is on, and turning one on
  polls at once. The hub answers `get_task_settings`, `set_task_settings` (refusing an
  `at_once` of 0 and a Basecamp source whose project or list is not an id with
  `bad_request`, and a tracker project another herder project has with `conflict`; a change
  polls at once), and `list_tasks` with the **For the agent** section: every picked-up task of
  a tracker that is on, by herder project. Members see every project's agent tasks, as the
  hub shows them every session. **Assigned to me** and `start_task` are P42.6's, and refused
  with `unsupported` until then.
- **`list_tracker_projects`** lists through the project connection, by name: Basecamp's
  active projects (`projects.json`), each with the to-do lists of its to-dos tool (none when
  the tool is off), and every Jira project the account sees (`project/search`), keyed by its
  key. It is refused with `unsupported` while the integration is off or has no project
  connection, and with `unavailable` when the tracker cannot be reached or refuses.
- **Credentials.** Every tracker call takes the project connection's credential from
  `Trackers::credential` (P42.2) at the time. The Basecamp person whose to-dos are the agent's
  is the connection's `account_id`; a Jira issue's page is under the API token's site, or the
  OAuth connection's `site`.

### Decided in P42.6

- **Assigned to me.** `list_tasks` adds, for the asking person, the open tasks assigned to them
  through their own connection to each tracker that is on: Basecamp's to-dos assigned to the
  connection's person (the `my/profile.json` person P42.2 records, so no extra call), and
  Jira's issues assigned to them that are not done. A task carries the herder project a
  source links its tracker project to, else none, and its state from its latest run; one
  herder never ran is `new`. A Jira task's tracker project name is its project key unless a
  source names it. A tracker their connection cannot list is left out of the answer, and the
  hub logs why; the rest still answer.
- **Shown once.** A task both assigned to the person and picked up for the agent is listed
  once, in **For the agent**. That section is the same for everyone and is where the run
  that picked it up shows; **Start** still sits on it there.
- **Order.** **Assigned to me** first, then **For the agent**; in each, by herder project, with
  tasks of unlinked tracker projects last.
- **Start.** `start_task` finds the task as the agent picked it up, else through the
  person's own connection: among the to-dos assigned to them in Basecamp, or any issue
  their Jira account can read. Without their own connection, a task the agent never picked
  up is refused with `not_found`, as is one their connection cannot find. The run goes to
  `project_id` when given, else to the herder project the task's tracker project feeds;
  with neither, it is refused with `bad_request`. It is refused with `conflict` while the
  task's latest run is pending or running. The prompt, provider, model, account and
  permission are the run's project's task settings. The run is `by_hand`, acting for the
  person, and does not count toward **At once**; its retry is too.
- **Who writes back.** The project connection when the task's tracker project is linked by
  a source (a task the agent picked up always is) and the integration has a project
  connection; otherwise, for a run started by hand, the starting person's own connection.
  A task not picked up has its tracker project from its page (Basecamp's
  `/buckets/<project>/`) or its key (Jira's `ENG` of `ENG-42`). The task is read for the
  prompt through the same connection.
- **Handing back** is P42.5's on either connection. On a linked project the project
  connection's person is replaced by the creator, so the person who started it stays
  assigned alongside the creator; through the person's own connection the person is
  replaced by the creator.
- **Closed in tracker** applies to the agent's runs only. A run started by hand on a task
  that is no longer the agent's, such as one handed back, is never closed in tracker by the
  poll or at its end, and Start clears a task's closed mark.

### Decided in P42.8

- **Where Tasks is.** On the Mac and Linux it is a sidebar section after Sessions. On iPhone
  it is a page of the Projects tab, from its toolbar.
- **Which hubs.** Tasks asks every connected hub this device is on with `list_tasks` when it
  or a project's list shows, on pull to refresh or Reload, every 30 seconds while either
  shows, and after a Start. A hub too old for tasks lists none; one that fails says so over
  the tasks, which keep what it listed before.
- **Groups.** In each section, a herder project's tasks are under its name, the projects in
  name order; a tracker project no herder project takes tasks from is under "Basecamp ·
  Website" (its tracker and name), after them. A task keeps the order its hub listed it in.
- **A task's row** shows its tracker's logo, its title, and its state, with the tracker
  project when the group does not name it, the hub when there are several, and why it
  failed. **Session** opens its run's session in herder, **Pull request** its pull request,
  and the row its page on the tracker.
- **Start** shows on new, PR open, failed and closed in tracker tasks; the hub refuses a
  queued or running one. On a task of an unlinked tracker project it is a menu of the herder
  projects to run it in. A refusal shows over the tasks as "Couldn’t start “<title>”." and the
  hub's reason as a sentence.
- **A project's count** is its agent tasks that are new, queued or running, shown in its
  header only when there are some; it opens Tasks filtered to the project, with **Show all**.

## Work items

| Item | Scope |
| --- | --- |
| [P42.1 · [CONTRACT] Tracker tasks in the protocol and hub store](https://github.com/herder-sh/herder/issues/1320) | Protocol: tracker connections (yours and the project's), sources on projects, tasks and their states, Start, the integrations' settings, and runs that carry a task in place of a job. Hub store: connections (secret references), sources, picked-up tasks and task runs. |
| [P42.2 · Tracker OAuth on the hub](https://github.com/herder-sh/herder/issues/1321) | OAuth for Basecamp and Jira through the owner's own OAuth apps: the authorize link, the hub's callback, token storage as hub secrets, refresh, and disconnect. Jira API tokens for the project connection. |
| [P42.3 · Basecamp client](https://github.com/herder-sh/herder/issues/1322) | List to-dos assigned to a person across projects or in a source; read a to-do's description, comments and attachments; comment; reassign. Tested against recorded fixtures. |
| [P42.4 · Jira client](https://github.com/herder-sh/herder/issues/1323) | The same for Jira Cloud, using JQL, and removing a label. Tested against recorded fixtures. |
| [P42.5 · The hub runs agent tasks](https://github.com/herder-sh/herder/issues/1324) | Polling, the picked-up record, **At once**, the prompt template, task runs placed as P36 runs, writing back, handing back, retry once, and "closed in tracker". Tests with the fake adapter and fake trackers. |
| [P42.6 · Start a task by hand](https://github.com/herder-sh/herder/issues/1325) | Your assigned tasks across trackers, Start acting for the person, the project picker for unlinked tracker projects, and writing back through the person's connection. |
| [P42.7 · Basecamp and Jira in Integrations](https://github.com/herder-sh/herder/issues/1326) | Integration pages on Mac, iPhone and Linux: connections, machines, turning on and off. Project settings: sources, template, **At once**, provider, model, account and permission. `docs/screens.toml` entries, with web as `todo`. |
| [P42.8 · The Tasks screen](https://github.com/herder-sh/herder/issues/1327) | The Tasks screen and the project count on Mac, iPhone and Linux. `docs/screens.toml` entries, with web as `todo`. |
