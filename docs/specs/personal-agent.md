# P39 · Personal agent

Each person gets one chat, their **personal agent**, that runs all their work in herder.
Today a person talks to every session on its own and must remember which one does what.
With a personal agent they say what they want in one place. The agent finds the session the
message is about or starts a new one, follows the work to the end, and reports back. The
person can still open any session and talk to it directly.

Prior art: OpenClaw and Hermes Agent both run one long-lived front-door agent that keeps its
memory in files, compacts its own context, and hands real work to other sessions through
tools. Their lesson, kept here: the front door holds **pointers and summaries, not the work
itself**.

## Decisions

### One per person, per hub

- Every person on a hub, owner or member, has one personal agent. It acts with that
  person's role: an owner's agent can do anything the owner can, and a member's agent never
  gets a shell or a terminal, as the member doesn't.
- One personal agent is reachable from every surface: pinned at the top of the session list
  in the Mac, iPhone and Linux apps and the TUI, and in Slack and Telegram (below). Each
  surface shows the same conversation.
- Each person names their own agent. The hub sets the default name, and only owners change
  it. The name is shown everywhere and given to the agent in its prompt. A future voice
  panel will use it as the wake word, so a shared panel wakes the right person's agent by
  name. The voice panel is not part of this phase.
- Each hub has an **agent prompt** that every personal agent on it gets, edited by owners in
  the hub's settings. It is the only thing personal agents share.

### It runs the work end to end

- It works on its own nearly all the time. When a session it runs asks a question or an
  approval, the agent answers it. It asks its person only about **what** they get: scope,
  product behaviour, UX trade-offs. **How** the work is done is its own decision: the
  approach, retries, merging, deploying.
- It has every power its person has: every session on every machine, secrets through the
  hub's secret tools (it never sees a value), commands, merges and deploys. Provider login
  tokens stay out of reach, as everywhere in herder.
- It never edits code itself, so file contents and build output stay out of its context.
- **Big work gets its own visible session**: a top-level session that can run its own
  children, which the agent watches. Big means it touches more than one crate or app, needs
  design choices, likely needs more than one PR, or will take more than about 30 minutes.
  The person can always say "make this its own session".
- **Small work runs in a hidden helper**: the agent's own child. It does not show in the
  session list. In the agent's chat it shows as a card that opens. The person can
  **promote** a helper into a visible session.
- It creates scheduled jobs whenever the person asks or the work needs them, with the
  `schedule` tool. Their runs report to the agent, not to the person.
- It messages the person on its own only when work finishes (merged, deployed), is blocked,
  or needs their decision. Everything else goes into the ledger quietly.

### It knows every session

- It sees every session on every machine of the hub, including ones it did not start. A
  session joins its ledger when the person mentions it or the agent acts on it.
- Every session keeps a short **summary** of what it is about, written by the same small
  model that writes titles, refreshed when the session goes idle. The agent finds "the
  padding thing" by summaries and titles.
- The agent works with the top of each tree: it messages a session's parent, never a child
  that another session runs, so no session gets orders from two bosses.
- When the person talks to a watched session directly, the agent gets a short note and
  updates the ledger.

### Ledger and memory, not a long transcript

- The **ledger** has one entry per piece of work: goal, session, status, decisions, PRs and
  open questions. It is the agent's working state.
- **Personal memory** holds what the agent learns about its person: preferences, how they
  like things done. The agent writes memory on its own and says so in one line ("noted:
  …"), so the person can catch a wrong one. The person can say "remember …" and "forget …".
- Decisions about a product belong in the repo (specs and issues), written by the session
  doing the work, as AGENTS.md already asks. The agent does not keep a copy.
- The ledger, memory, name and agent prompt live **on the hub**, so the agent can move
  between machines.
- The agent's own conversation is an ordinary session, and its CLI compacts it as any
  session's does. herder adds no rotation and no rebuilt context: what matters is in the
  ledger and memory, which the agent reads through tools, so compaction loses only small
  talk, still searchable in the journal. Revisit only if it drifts in practice.

### It runs on the best machine

- The hub places the agent, as it places a scheduled run: a connected machine marked 24/7,
  has an account with room for the provider, then the fewest running sessions. If
  that machine goes away, the hub places it again and the agent carries on from its ledger.
- That placement becomes the hub's own, used by scheduled runs, `spawn` with `needs`, the
  personal agent, and a new **Best machine** choice when anyone creates a session.
- Placement needs, in order: the machine is online and in the work's set of machines (P39.13),
  meets `needs`, **has
  the project cloned**, and has a usable account of the provider; then the most account
  headroom; then the lowest load. When nothing fits, the work waits and the agent tells its
  person why ("waiting: no online machine has herder cloned"). Cloning a project onto a
  machine on its own is later work.

### Chat surfaces

- Every message to a Slack or Telegram bot goes to the sender's personal agent, which
  answers in that thread and posts updates there for work started from it. A bot no longer
  starts a session for each new thread. The agent decides when a new session is needed.
- Each sender reaches their own agent with their own role. Nobody acts with someone else's
  agent, and a sender who is not a person on the hub reaches none.

### Defaults set while writing the spec

The owner has not reviewed these yet. Change them here before they are built:

- The concept is called **personal agent** in code and docs; people see it by its name.
  The default name on a new hub is **Collie**. It is a weak wake word (it sounds like
  "Kelly" and "holy"), which the voice panel will have to deal with.
- No memory shared across people at first. The agent prompt and the repo play that role.
- A visible session the agent starts is owned by its person, as if they had started it.

### Decided in P39.1

- A client asks its hub with `place_session` and a `PlacementSpec`: project, provider, optional
  model, permission mode, `needs` and first prompt. An agent asks through its host with the same
  command carried as a schedule command (`ScheduleCommandBody::PlaceSession`), as the person who
  prompted it. `list_placements` and `cancel_placement` go with it, and the hub sends every
  request to clients as `placements` whenever one changes.
- The hub answers at once with the `Placement`: `starting` on the host picked, or `waiting` with a
  `WaitReason` and a message for the person, such as "no online machine has herder cloned". It
  follows it to `placed`, with the host and session. A waiting request is tried again every second
  and whenever a host changes, until it is placed or cancelled.
- One placement (`hub::schedules::place`) serves scheduled runs, `needs` children and placed
  sessions. Placed sessions add one rule before the others: the machine has the person on it, as
  an owner or a member. Hosts now report their members in `HostFacts.members` for that. Wait
  reasons follow the rule order: `no_machine`, `needs`, `not_cloned`, `no_account`,
  `no_room`, and `refused` when only machines that turned it down fit.
- The hub sends the chosen host `start_placed_session`. The host creates the session as the
  person, in the permission mode asked (else the project's default), capped by
  `[hub_work] max_permission`, sends the prompt, and answers `placed_session_started`. A host that
  refuses or does not answer within ten seconds is passed over for that request for a minute. A
  host that is sent one again answers with the same session, not a second one.
- Requests live in the hub's memory only: a hub restart drops those still waiting. Placed ones
  stay listed for ten minutes.
- Placement needed the Scheduled jobs integration on, and used its ticked machines, with an
  `off` wait reason. P39.13 replaced that: Best machine needs no integration, and prefers the
  person's 24/7 machines.

### Decided in P39.2

- `herder-client-core` keeps a hub's `placements` as a live value, `Machine.placements` (also in
  the FFI's `Machine`): everyone's requests, replaced by each list the hub sends, empty while not
  connected. This adds a field to its public API.
- **Best machine** is the first choice of the machine picker of a project's new session, while a
  hub is connected (the first, with several). Since P39.14 it is also the default. A chat or a repository by path has none: placement
  needs a project. On the Mac, iPhone and Linux it is in the draft's machine menu, and the
  account then reads "Any Claude account": the machine picked starts it on one of its own. In the
  TUI it is the first row of the project's machines; its form has no path, and its account cycles
  the providers of every machine's accounts.
- The apps send the draft's first prompt with the request, as text only: a draft with
  attachments says to remove them or pick a machine. The TUI sends none, as its new session has
  no prompt.
- The draft then says where the request stands from the hub's `placements`: "Finding the best
  machine…", "Waiting: <the hub's message>" with Cancel, or "Starting a session on <machine>…".
  Once placed it opens the session: on its machine when the device is paired with it, else
  through the hub. A refusal puts the prompt back and shows the hub's message.
- Leaving a draft leaves its request to the hub: it is still placed, and the session shows in
  the list. Opening the project's draft again shows your own request still waiting or starting,
  with Cancel. In the TUI, Esc on a waiting request cancels it.

### Decided in P39.3

- A summary is journaled as a `summary_changed` event (`summary`, no `by`), projected to the
  session row and carried as `summary` on `SessionHead` and on the hub's `SessionSummary`.
  It is at most `MAX_SUMMARY_CHARS` (400) characters, one line (`clean_summary`).
- The summary job is the title job with its own instruction: same `[titles]` config, CLI,
  model and account; titles off means no summaries either.
- It runs each time a turn ends with no prompt queued (the session goes idle, or waits for
  background agents), so the first summary follows the first turn. One run per session at a
  time; turns that end during one ask for a single further run. An unchanged summary is not
  journaled again.
- Showing it under the title in the session list is left for P39.7; P39.3 is the contract and
  the daemon.

### Decided in P39.4

- A host carries both over its replication connection for the person who prompted the
  agent's session (`acts_for`), as it carries schedule commands (P36.8):
  `list_hub_sessions`, answered with `hub_sessions`, and `session_message`, answered with
  `session_message_result` (`herder_protocol::hub_sessions`). The hub takes them only from a
  host one of its owners owns, for a person on the hub; a person a machine knows only as a
  per-daemon user, not by passkey, is refused before anything reaches the hub.
- `overview` keeps this host's `sessions` and adds `machines`: every other machine that
  replicates to the hub, whether it is online, and its sessions as the hub's index summarizes
  them (title, project, status, branch, PRs, parent, task, summary). A
  person on the hub sees every machine's sessions, as in their own app. With
  the hub out of reach or the person refused, `machines_unavailable` says why and the call
  still succeeds. Without a hub neither field is present.
- `send_session` to a session this host does not have goes through the hub when the host
  has one. The sending host works out the message (sender, `message_id`, hop count,
  permission ceiling) from the sender's journal as for a local one; the hub forwards it, under
  an id of its own, to the host that has the session now; that host delivers it for the
  person with their role there, refusing a person it does not know, and then applies the same
  dedupe, permission check and hop limit as for a local message. A member reaches only
  machines they are on.
- The hub refuses a message itself: `not_found` when no other machine has the session,
  `host_busy` (60 s) when its machine is offline, `not_allowed` when its machine is not an
  owner's. The sender waits up to 60 seconds for the result, `overview` up to 10 for the
  index; a retry with the same `message_id` delivers once.

### Decided in P39.5

- The state lives in the hub's own database (`db/hub.db`, `herder-daemon`'s `hub::store`), as
  scheduled jobs do: tables `personal_agent_defaults` (one row; none means the defaults),
  `personal_agent_names`, `ledger_entries` and `personal_facts`. Every per-person row carries
  its person id, and every read and write is keyed by it: an entry or fact id of another
  person's is answered `not_found`, as one that never existed.
- Client commands, on a hub only (a host answers `unsupported`): `get_personal_agent`,
  `set_personal_agent_name` (no name returns to the hub's default),
  `set_personal_agent_defaults { default_name, prompt }` (owners only), `list_ledger`,
  `put_ledger_entry { entry_id?, entry }` (no id adds an entry; an id replaces every field of
  it, as `edit_schedule` does), `delete_ledger_entry`, `get_personal_memory`,
  `set_personal_fact { fact_id?, text }` and `delete_personal_fact`. They answer
  `personal_agent` (`PersonalAgent { name, named, default_name, prompt }`), `ledger`,
  `ledger_entry`, `personal_memory` and `applied`. Each acts on the sender's own state; no
  command names a person. Members read the agent prompt too: their agent gets it anyway.
- A ledger entry (`LedgerEntry`) is an id, a one-line goal, an optional session (`session_id`
  and `host_id`), a status (`active`, `blocked`, `done`, `dropped`), decisions, PR URLs and
  open questions as lists of text, and when it was created and last changed. The ledger lists
  most recently changed first.
- A fact (`PersonalFact`) is an id, one line of text and when it was learned. Personal memory
  is a type and table of its own, not the bot memory's `BotFact`: it has no chat thread, place
  or teller. Facts that look like secrets are refused, as bot facts are.
- Caps: names 40 characters (`MAX_AGENT_NAME_CHARS`), the agent prompt 16 KiB, 100 facts of
  300 characters each, 500 ledger entries of 16 KiB of text each. The agent deletes old entries
  to make room; nothing is pruned on its own.
- The host-to-hub path is P36.8's: the host carries `personal_agent_command` for a person
  (`acts_for`) over its replication connection, answered with `personal_agent_command_result`.
  It carries every personal agent command but `set_personal_agent_defaults`, which owners set
  themselves. The hub takes it only from a host whose latest facts name an owner of the hub,
  authorizes it by the person's role as for their own client, and applies it to that person's
  state.
- No pushed event yet: clients read with the commands when they show the state (P39.7), and
  the agent reads through its tools (P39.6). A push to a person's own clients needs the hub
  to tell clients apart by person, and comes when an app needs the state live.
- A revoked person's state stays in the store, reachable by nobody.

### Decided in P39.6a

- A personal agent is a chat session marked as its person's: `session_created` carries
  `personal_agent` (the person), projected to the store's `sessions.personal_agent` and carried
  as `personal_agent` on `SessionHead` and the hub's `SessionSummary`. Its children are its
  hidden helpers; the apps leave them out of the session list.
- The hub starts one with `start_personal_agent` (`PersonalAgentStart { placement_id,
  person_id, prompt }`) to the host it picked; the host answers with P39.1's
  `placed_session_started`.
- `PersonalAgent` gains `session` (the machine and session it runs in now) and `waiting` (why
  none runs), so the apps can pin it.
- `promote_session { session_id }` makes a helper a visible top-level session: the helper
  journals `session_promoted { from_parent }`, `by` the user who promoted it, its projection
  drops its parent, and it acts for that user from then on. Only a child, on the same machine,
  of a personal agent's session is promoted; one with a request waiting for its agent is
  refused until the agent answers it.
- No hub store change: the sessions an agent watches are its ledger's, and scheduled runs
  report to the agent of the person who created the job (P39.6).

### Decided in P39.6

- **Who runs it.** The hub's `hub::personal_agents` gives every person on the hub one agent
  while the Personal agent integration is on (P39.13), and checks every second. It places the
  agent the way it places any session, with no project: a machine marked 24/7 that is online,
  is owned by one of the hub's owners, has the person on it and has an
  account with room. When nothing fits, the person's `PersonalAgent.waiting` says why. A host
  that refuses, or does not answer within the offer timeout, is skipped for a minute. The hub
  takes the newest live marked session in its index as the person's current agent, so it finds
  the agent again after a restart.
- **The session.** It is a chat on the hub's default account choice for the machine. Its CLI
  runs read-only: no shell, no edits. Its herder tools act with its person's authority, capped
  by the machine's `[hub_work] max_permission`. That cap applies to the permission ceiling of
  its messages, its helpers' modes and the sessions it starts. Its `command` runs as its
  person through the daemon's own agent control. That control never opens a terminal for any
  agent, and a member is refused one by role anyway.
- **What it is told.** The MCP `initialize` instructions add the agent's rules, its name and
  the hub's agent prompt. Its first prompt, written by the hub and sent as the person, holds
  its name, the agent prompt, its ledger and memory, and, after a move, its last conversation:
  the old session's items as the handoff condenses them (`handoff::transcript`, 8,000 tokens),
  as `person:`, `you:` and `note:` lines. A brand-new agent replies with one line. A moved
  agent carries on without saying anything.
- **Moving.** An agent whose machine stays disconnected for 5 minutes is placed again and
  seeded from the old session. One its person archived is replaced at once, without the old
  conversation. `Server::personal_agent_grace` shortens the 5 minutes for tests.
- **Its tools** (`Tool::AGENT`, served only to a session marked as an agent):
  - `ledger` and `memory` carry P39.5's commands through the host.
  - `search_history` searches this person's agent sessions on the agent's own machine,
    newest first.
  - `start_session` starts a visible session as the person, on this machine when it has the
    project, else through `place_session` (which then needs a `provider`, and waits up to a
    minute for the session). It then adds an active ledger entry.
  - `promote` runs `promote_session` as the person and adds a ledger entry.
  - `spawn` from an agent needs the helper's `project_id`. The helper is a non-chat child on a
    new worktree of this machine's clone. A helper whose `needs` this machine lacks is refused
    with a pointer to `start_session`.
- **Parent, not child.** `send_session` from an agent is refused for a session on its own
  machine that is another session's child, and names the parent. The hub checks a child on
  another machine (P39.9).
- **Notes.** The hub reads each batch as it replicates. A session is watched when an active or
  blocked ledger entry names it, or when it is the agent's helper. The agent gets an agent
  message from that session when:
  - a turn finishes, with its final message and PRs;
  - a turn fails;
  - it asks a question or an approval, with the ids;
  - the person writes to it directly. A session's first prompt is not counted, since that
    opens the work.

  Each note goes to the agent's machine as a hub-originated `session_message`, keyed
  `herder-note:<session>:<seq>` so a resent batch delivers nothing twice. While that machine is
  away the note waits on the hub (P39.10). The agent answers a watched session's question with
  `command answer_question` (on another machine through the hub since P39.9), or with `answer`
  for a helper's routed question.
- **Scheduled runs.** When a host reports a run done or failed, the agent of the person who
  created the job gets a note, keyed `herder-run:<run>`. Missed runs are not reported.

### Decided in P39.7

- No client-core change: `Machine.person_id`, `SessionHead.personal_agent` and
  `SessionHead.summary` already carry what the apps need, and each app sends the personal
  agent commands to its hub itself.
- The agent's session is the newest live session any connected machine lists with
  `personal_agent` equal to that machine's `person_id` (the TUI also takes
  `PersonalAgent.session` when no listing is marked). Only a connected hub that knows the
  device as a person gives an agent. Its subtree (the agent and every helper below it) is left
  out of every list; the agent is pinned instead.
- Where it is pinned: at the top of the Board (Sessions) and the chats on the Mac, iPhone and
  Linux, and at the top of the TUI's session tree. The row is the agent's name over its
  summary; while no agent runs it says `Waiting: <the hub's reason>` and does not open.
- The apps ask `get_personal_agent` when the hub connects, whenever the listed agent session
  appears, goes or changes, when the hub's Personal agent settings open, and after each save
  (whose answer is the agent). No polling: a changing wait reason shows once the agent
  session changes or the settings open.
- In the agent's transcript each `child_spawned` is a helper card: title, state and summary,
  **Open** and **Promote**, which sends `promote_session` to the helper's machine. A promoted
  helper loses its parent (`session_promoted`) and so shows in the lists. The TUI numbers its
  cards: `/helper <n>` opens one, `/promote [n]` promotes it, or the open helper.
- Settings live on the hub's page (Overview), under **Personal agent**: "Your agent's name",
  blank for the hub's default (`set_personal_agent_name` with no name). Owners also see
  **Every agent on this hub**: the default name and the agent prompt, saved together with
  `set_personal_agent_defaults`; P39.14 moved these to the Personal agent integration's page. Members do not see the defaults. The TUI does it with
  `/agent` (says the name), `/agent name [<name>]`, and for owners `/agent default <name>`
  and `/agent prompt <text>`.
- The summary shows on one line under the title of every session row on the Mac, iPhone and
  Linux, and under each top-level session of the TUI's tree, where a second line is all the
  sidebar has room for.

### Decided in P39.8

- **Who reaches which agent.** On a host linked to a hub, every direct message and every
  mention to a Slack or Telegram bot, from someone its allowlist lets drive there (`dm`,
  `channels`), goes to the sender's own agent: the person is the allowlist entry's linked
  herder user, as the host knows them by passkey on the hub. It always goes through the hub
  (`agent_prompt`, `herder_protocol::bot_agents`), even when the agent runs on the bot's own
  machine. The agent's machine sends it as a prompt from the person, with their role there, so
  the app shows it as theirs. Its text carries what the thread said before it, and its files, as
  a session's prompt did.
- **When no agent takes it.** A sender linked to no person on the hub gets a note only they see,
  saying an owner links them under Bots. A person not on the hub, the personal agent off, an agent waiting
  for a machine or still starting, and an agent's machine that is away are refused by the hub,
  and the bot posts the reason in the thread.
- **Answers.** The hub follows the agent's journal as it replicates. The turn a forwarded prompt
  starts, found by its prompt id (P39.10), answers in that thread (`agent_post`, `reply`): its
  final message, "Stopped.", or the error it stopped on. The bot shows the thread working until then. In a
  channel each post starts "For ‹name›:", so two people's agents in one channel are told apart;
  in a direct message it does not.
- **What the agent says on its own.** A turn a note starts posts its final message in the
  thread the work was started from: the thread whose prompt's turn was running when the agent
  put the work's session in its ledger (`start_session` does) or spawned it as a helper.
  Anything else, such as a scheduled run's report, goes to the thread its person wrote in last;
  before they wrote in any, nowhere. The agent answers a note its person need not hear of with
  only `(quiet)`, which posts nothing; its rules say so. The hub keeps these threads across its
  restarts (P39.10).
- **No session per thread.** With a hub, the bot starts and links no session, posts no
  session's events (old linked threads go quiet), sends no `notify` messages, and has no
  commands: `sessions`, `continue`, `use`, `status` and `help` are sent to the agent like any
  message, which finds sessions and picks projects itself. A bot's defaults and channel bindings
  are unused there.
- **Without a hub** there is no personal agent, so a bot works as before: a thread is a session,
  with its commands.
- Known limits, left for later: a hub link removed while the daemon runs takes effect for bots
  at its restart. P39.11 lifted the other two.

### Decided in P39.11

- **Questions.** A question the agent asks its person (`question_asked` in its own session) goes
  to the thread its turn answers in: the prompt's thread for a turn a chat started, posted as
  its answer (so the thread stops showing "working…"), or for a turn a note started the thread
  the note's work reports to, as something it says on its own. A turn started in the app asks
  in no chat. The post is the question, its choices as a list, and "Reply here to answer."
- **Answers.** While it is open (until it is answered, or its turn ends), the next message from
  that thread is the answer: the hub forwards it with the question's `question_id`, and the
  agent's machine answers the question with it as text, with its files, as the person with
  their role there (`answer_question`). A message from any other thread is a prompt, as
  before. A question answered meanwhile, such as in the app, makes the message a prompt. The
  result says `answered`; the hub then stops waiting for that prompt's turn, and the running
  turn answers in the thread the answer came from.
- **Stop.** The chat's own Stop (Slack's, on an agent thread) and the Stop button the bot puts on
  its "working…" message (Telegram's, and Slack's where it shows no agent status) send
  `agent_stop` for the presser, through the hub as a prompt goes, and the agent's machine
  interrupts the agent's running turn as the person. It stops the presser's own agent, whatever
  thread its turn came from: nobody stops someone else's. The thread stops showing work at
  once; the turn's thread gets "Stopped." as before. With nothing running, the presser alone is
  told "Your personal agent is not working on anything."
- **The bot page.** On a machine linked to a hub (as `get_hub_link` says), the Mac, iPhone and
  Linux bot page shows **Messages**, "Each person talks to their own personal agent", saying
  which hub, how to answer and stop, and that a person not linked to a herder user reaches no
  agent, in place of New threads and Channels, which such a bot does not use. Without a hub the
  page is as before, `use ‹project›` included, as such a bot still takes it. The person sheet's
  switch hints still describe a bot without a hub; left for later.

### Decided in P39.9

- **Answers across machines.** An agent's `command` `answer_question` or `answer_approval` for a
  session its machine does not have goes through the hub when the machine has one, as a
  `session_answer` (P39.9a) for the person the agent acts for. The hub routes it like P39.4's
  `session_message`: it takes it only from an owner's host for a person on the hub, forwards it
  under an id of its own to the host that has the session now, and refuses it itself with
  `not_found`, `host_busy` (60 s) or `not_allowed`. That host answers it as the person, with
  their role there, as their app would; the session journals the answer `by` them. The sender
  waits up to 60 seconds. This works for any agent with `command`, as `send_session` across
  machines does, not only personal agents.
- An answer to another machine's session carries no images or files, and is refused if it
  has any: answer in text. As on one machine, an answer to a question that is no longer open
  is `applied` and changes nothing.
- **Parent, not child, across machines.** The hub refuses a `session_message` from a
  personal agent's session to a session its index lists as another session's child, with
  `not_allowed`, and names the parent. It reads both from its index: the sender's
  `personal_agent` and the target's `parent`. This needs no contract change. A child the
  index does not list yet is not found anyway.

### Decided in P39.10

- **Notes wait for the agent.** The hub keeps every note in its database (`agent_notes`, once per
  person and message id, 200 per person at most: the oldest make room) until the agent's
  machine answers that it took it, or refuses it as `not_allowed`. A note raised while the
  agent's machine is away, or while the agent is being placed again, is sent when the hub next
  sees the agent run on a connected machine: when the hub starts, when the machine comes back,
  and when the agent starts on another one. Sent again, a note the agent's session took before
  is taken once, by its key. A note for a person with no agent waits the same way.
- **Threads survive a hub restart.** The thread each piece of work was started from
  (`agent_work_threads`; the first one stays) and the thread each person wrote in last
  (`agent_last_threads`) are kept in the hub's database and read back when it starts. Prompts
  forwarded and not answered yet, and which thread's turn runs now, are still in memory only: a
  prompt whose turn starts across a hub restart is answered in the app only.
- **A prompt's turn is found by id.** The hub forwards a bot's prompt with a `prompt_id` of its
  own; the agent's machine queues it under that id, and a prompt's `user_message` item carries
  its queued prompt's id (every prompt's, not only these). The hub finds the turn by that id,
  so the same text typed in the app is never answered in the thread.

### Decided in P39.13

The default that machines running a personal agent or a Best-machine session are those ticked
in the Scheduled jobs integration, which must be on, was never the owner's, and is gone: the
personal agent is a separate feature.

- **The personal agent is its own integration, off by default.** Its enabled flag is in the
  hub's store (`personal_agent_integration`; a row while on). Owners turn it on with
  `set_personal_agent_enabled { enabled }`, answered with `personal_agent`; everyone reads it
  as `PersonalAgent.enabled`. While off, no agent is placed, `waiting` is "the personal agent
  is off on this hub: an owner turns it on in the herder app, under Integrations", and the hub
  refuses bot messages to an agent with that reason. An agent already running when it is
  turned off is left as it is.
- **Where it runs.** While on, an agent runs on a connected machine marked 24/7 (the machine's
  own `[hub_work] always_on`, set on its page; `scheduled-jobs.md`, P39.13) that one of the
  hub's owners owns and the person is on, ranked by the shared placement: account headroom,
  then load. With none marked, its `waiting` says "no machine marked 24/7 that has you on it
  is online: an owner marks one 24/7 on its page in the herder app".
- **Best machine and `start_session`** need no integration: they place on the connected
  machines marked 24/7 that the asking person is an owner or member of; while none of those
  is marked, on every connected machine the person is on. Either way the machine must have
  the project and a usable account (and meet `needs`), ranked the same way, so a 24/7 machine
  is taken over an unmarked one with more room, and a marked one without the project makes
  the request wait rather than fall back. `WaitReason::Off` is gone; with no machine the
  reason is `no_machine`, "no machine that has you on it is online".
- **Scheduled jobs** uses the same 24/7 mark instead of machines ticked in it; its switch
  stays, and `spawn` with `needs` follows it as before.
- The 24/7 switch on the machine page and the Personal agent integration in the apps are
  P39.14.

### Decided in P39.14

- **24/7 on a machine's page.** Hub work, on a machine's page in the Mac, iPhone and Linux apps,
  has a **24/7** switch above the permission cap, saved with `set_hub_work` and keeping the cap,
  as the cap keeps the mark. "On around the clock: runs scheduled jobs and personal agents". The
  section shows only to the machine's owners, as before: `get_hub_work` answers owners only, so
  a member cannot read the mark, and showing it read-only to members needs a contract change
  (the hub telling clients each machine's mark), left for later. The TUI's machines panel marks
  the selected machine 24/7, or not, with `c`, for owners, and says which it now is.
- **Which machines are 24/7.** No client command lists them. The apps ask `get_hub_work` of each
  machine the hub lists (`hosts`) that the device owns and is connected to, and list those
  marked, each opening its page (`AlwaysOnSection`, `linux/src/always_on.rs`). Machines this
  device does not own go unsaid; with none, the list says only their owners see the mark. The
  same list shows on the Personal agent page and on Scheduled jobs' page while it is on, in
  place of the machine checkboxes P39.13 removed: "Each run goes to one of the hub owners'
  machines marked 24/7 that has the job's project."
- **The Personal agent integration.** Integrations on the Mac, iPhone and Linux has a
  **Personal agent** row after Scheduled jobs, on the hub the person's agent lives on (the first
  connected hub that knows this device as a person, as for the pinned row): "On", "On · waiting"
  while the hub gives a wait reason, "Off" with Set up (owners only), or "Needs a hub". Its page
  has the on/off switch (owners; read-only for members), the hub's wait reason as a warning
  callout, for owners **Every agent on this hub** (default name and agent prompt, moved here
  from the hub's page), and the 24/7 machines. The hub's page keeps only "Your agent's name",
  which every person sets for themselves. In the TUI, which has no Integrations, owners use
  `/agent on` and `/agent off`, and `/agent` says when it is off.
- **Best machine is the default.** A project's new session starts on Best machine whenever a
  hub is connected, on the Mac, iPhone and Linux (the draft) and in the TUI (the cursor starts
  on it), so a person only types the prompt. Picking a machine still works, and the draft keeps
  that choice. The menu says "On your 24/7 machines" under it (the TUI: "your 24/7 machines").
  A chat or a repository by path has none, as before.
- **Copy.** The apps no longer say that Scheduled jobs must be on for Best machine or the
  personal agent.

### Decided in P39.18a

- `PlacementSpec` gains `images` and `files`, as `send_prompt` has them, sent with the session's
  first prompt; a request may carry them with no text. This replaces P39.2's text only.
- `HostFacts` gains `placed_attachments` and `image_providers`: whether the host sends what a
  placed session carries, and the providers it can send images to. The hub places a session with
  images or files only on a host that takes them; with none it waits (`needs`), saying to update
  herder on the machines, or that the provider takes no images. So a host older than this is
  never sent one, rather than starting it without them.
- The hub refuses at once what `send_prompt` would refuse for its type or size, and holds at most
  64 MB of images and files, in memory, for requests not placed yet; it refuses more
  (`unavailable`). It drops a request's once it is placed.
- A host has ten seconds to answer, as before, and a second more for each 256 KB it is sent,
  with the requests before it. A session it says it started later still counts, unless another
  host was first: the request goes to no other. Bytes
  of a message still coming count as the hub being heard, so a slow link brings a large one
  without the host hanging up.
- A hub older than this ignores the images and files, so a client sends them only to a newer one.

## Contract changes

| Contract | Change |
| --- | --- |
| `herder-protocol` | Creating a session placed by the hub (Best machine). A session summary on session heads. Agents read the hub's session index and send to a session on another machine. Personal agent commands and events: name, agent prompt, ledger and memory. |
| `herder-store` | A session's summary. |
| Hub store | Ledger entries, personal memory, agent names and the hub's agent prompt. |
| `herder-protocol` (P39.5) | `get_personal_agent`, `set_personal_agent_name`, `set_personal_agent_defaults`, `list_ledger`, `put_ledger_entry`, `delete_ledger_entry`, `get_personal_memory`, `set_personal_fact`, `delete_personal_fact`; `personal_agent_command` from a host to its hub for a person, answered with `personal_agent_command_result`. |
| `herder-tasktools` | `overview` and `send_session` across machines. Ledger, memory and session-search tools for the personal agent. |
| `herder-protocol` (P39.6a) | `personal_agent` on `session_created`, `SessionHead` and `SessionSummary`; `session_promoted` and `promote_session`; `start_personal_agent`; `session` and `waiting` on `PersonalAgent`. |
| `herder-store` (P39.6a) | `sessions.personal_agent`; `session_promoted` clears a session's parent. |
| `herder-protocol` (P39.8a) | `agent_prompt` and `agent_prompt_result` from a bot's host through the hub to the agent's host and back; `agent_post` from the hub to the bot's host (`herder_protocol::bot_agents`). |
| `herder-protocol` (P39.9a) | `session_answer` and `session_answer_result`: an agent's answer to a question or approval request of a session on another machine, through the hub and back (`herder_protocol::hub_sessions`). |
| `herder-protocol` (P39.10a) | `prompt_id` on a forwarded `agent_prompt`: the id the agent's host queues it under; a prompt's `user_message` item carries its queued prompt's id. |
| Hub store (P39.10a) | `agent_notes` (notes not delivered to an agent yet), `agent_work_threads` and `agent_last_threads` (the chat threads an agent's posts go to). |
| `herder-protocol`, hub store (P39.13) | `set_personal_agent_enabled` and `PersonalAgent.enabled`; the hub's `personal_agent_integration` table; `always_on` on `HostFacts` and `HubWorkSettings`; `WaitReason::Off` removed. |
| `herder-protocol` (P39.11a) | `question_id` on a forwarded `agent_prompt` that answers the agent's question, and `answered` on its result; `agent_stop` from a bot's host through the hub to the agent's host, answered with `agent_prompt_result`. |

## Layers

Parent issue: [#1218](https://github.com/herder-sh/herder/issues/1218).

Each layer lands on a product that already works end to end.

1. **[P39.1](https://github.com/herder-sh/herder/issues/1219) [CONTRACT] The hub places any session.** One placement for scheduled runs, `needs`
   children and new sessions, including the project-cloned and load rules.
2. **[P39.2](https://github.com/herder-sh/herder/issues/1220) Best machine when creating a session**, on Mac, iPhone, Linux and the TUI.
3. **[P39.3](https://github.com/herder-sh/herder/issues/1221) [CONTRACT] Every session keeps a summary**, refreshed when it goes idle, shown in the
   session list.
4. **[P39.4](https://github.com/herder-sh/herder/issues/1222) [CONTRACT] Agents see and message every session through the hub.** `overview` lists
   every machine's sessions; `send_session` reaches one on another machine.
5. **[P39.5](https://github.com/herder-sh/herder/issues/1223) [CONTRACT] The personal agent's state on the hub.** Ledger, memory, names and the agent
   prompt.
6. **[P39.6](https://github.com/herder-sh/herder/issues/1224) The personal agent runs.** Placed by the hub, one per person, with its tools, hidden
   helpers and promotion, watched sessions, notes when its person talks to one directly,
   and its own messages to its person.
7. **[P39.7](https://github.com/herder-sh/herder/issues/1225) The personal agent in the apps.** Pinned at the top of the list, its name and the hub's
   agent prompt in settings, helper cards, on Mac, iPhone, Linux and the TUI.
8. **[P39.8](https://github.com/herder-sh/herder/issues/1226) Bots talk to the sender's personal agent.**
9. **[P39.9](https://github.com/herder-sh/herder/issues/1279) The personal agent acts on sessions on other machines.**
   Answers a watched session's question there, and the parent-not-child rule there.
10. **[P39.13](https://github.com/herder-sh/herder/issues/1311) [CONTRACT] A 24/7 mark on machines; the personal agent is its own
    integration.** Off by default; agents run on machines marked 24/7, Best machine on the
    person's 24/7 machines, else any they may use.
11. **[P39.14](https://github.com/herder-sh/herder/issues/1312) 24/7 machines and the Personal agent integration in the apps.**
    The 24/7 switch on a machine's page, the Personal agent row and page in Integrations, the
    24/7 machines on Scheduled jobs, and Best machine as the default.

## Done when

- [ ] A person asks their agent for a feature from the app. The agent starts a visible
      session, answers its questions, and reports when the PR is merged. The person can
      open the session and talk to it, and the agent's ledger follows.
- [ ] A small fix runs in a hidden helper, shows as a card, and can be promoted.
- [ ] "How's the padding thing going?" reaches the right session on another machine, by
      its summary.
- [ ] The agent moves to another machine when its machine goes away and carries on from
      its ledger and memory.
- [ ] A member's agent cannot open a terminal or act beyond the member's role.
- [ ] A Slack or Telegram message reaches the sender's agent, the same conversation as in
      the app.
- [ ] The agent creates a scheduled job on request, and its runs report to the agent.
- [ ] All of this is tested with two or more daemons, a hub and the fake adapter, with no
      real provider.
