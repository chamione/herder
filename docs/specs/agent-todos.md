# P43 · Native tasks

A person sends their personal agent many requests at once and loses none. Each request
becomes one or more **tasks**. The agent keeps working until each task is done with a checked
result, and the person sees one list of tasks in the apps. A Basecamp to-do or a Jira issue
is a reference on a task, not a second kind of task.

Native tasks are the personal agent's **ledger** ([personal-agent.md](personal-agent.md),
Decided in P39.5), grown in place. No second store is added. In code and on the wire they
stay `LedgerEntry`; people see them as **Tasks**.

## Decisions

### A task

- A task is a ledger entry. One request can become one task or ten. A task and a session are
  not one to one: a task lists any number of **sessions**, and one session can appear on
  several tasks.
- The new fields are:
  - `from`: the prompt ids of the person's messages it came from
  - `refs`: what it is about. A ref is a Basecamp to-do or Jira issue (tracker and task id, as
    P42's `TaskRef`) or any URL, with an optional title, and is either **completes** (this
    task finishes that item) or **related**
  - `evidence`: what shows it is done
  - `blocked_on`: what it waits for, one of: a session, a question to the person, a **PR**
    (waiting on CI or a review), or a free-text outside wait
- A new status, **open**, means created but not yet worked on. The statuses are open,
  active, blocked, done and dropped.
- **The agent owns its tasks.** It creates, changes and completes them. The person does not
  tick, drop or add tasks in the app: they tell the agent.
- **Native tasks are never created in or mirrored to a tracker.** The only thing herder writes
  to a tracker for a native task is the write-back below.

### Nothing is lost

- The hub knows the prompt id of every message it forwards to the agent. When the turn a
  message started ends and no task names that prompt id in `from`, the hub sends the agent
  **one** note listing those messages: add a task, or answer `(quiet)` when one needs none.
  A burst of messages gives one note. Each message is noted at most once.
- That check only finds a message with no task at all. So the agent's rules require it to
  go through the whole of each message and answer with the tasks it made from it, one line
  each. A request it missed then shows in its reply, where the person can catch it.
- The hub's capture and pick-up notes are **agent notes**, like the notes about sessions. The
  personal agent's chat hides them, as it hides other agent notes and quiet replies.
- The check reads the hub's own records. A compaction or a restart of the agent loses
  nothing.

### The loop

- A task is **idle** only while none of its sessions is running. The end of one of its
  sessions is not a sign that the task is done: the agent gets a note about that session as
  today, and the task stays as it is until the agent changes it.
- An open or active task that is idle, and that has not changed for 15 minutes, brings the agent back to it with a note. The gap then grows to 60 and then 240
  minutes. After the third note the hub sends no more and marks the task **stalled**,
  which the person sees.
- A task blocked on a session, a question or a PR gets no notes and is never marked stalled.
  The agent gets one note when what it waits for moves: the session ends, the question is
  answered, or the PR's state changes (checks finish, a review comes in, it merges or
  closes), as the hub already tracks PRs. A free-text wait gets a note every 24 hours and is
  marked stalled after 3 of them.
- The agent's own changes to a task reset its notes. The hub's own writes do not.

### Done is checked

- `done` is refused unless the task has `evidence`, typed as `pr`, `deploy`, `answer` or
  `other`.
- A `pr` the hub tracks must be merged. Other evidence is taken on trust (see Settled in
  review).

### Questions and answers

The person asks the agent questions, and answers lost in the chat history make them ask
again. So questions are tasks too, both ways.

- **A question to the agent** is a task of kind **question**. When the agent answers, the
  answer is the task's evidence: a short text and its links, readable and copyable on the
  task without opening the chat, with a jump to the full message in the chat. The agent's
  rules make it record every answer this way.
- **A new answer is unread** until the person has seen it on the task or in the chat. The
  hub keeps when the person last saw each task. Answers are found by text search and by a
  filter ("Answers", with "Unread" as a quick filter).
- **A question the agent asks the person** shows under **Needs you** until answered, and can
  be answered right there. The answer reaches the agent as the person's own message, tied to
  that task: it answers the agent's open question (`blocked_on` a question) when there is
  one, or otherwise goes to the agent as a prompt from the person. Either way its prompt id
  joins the task's `from`.
- **From the agent's chat**, the open questions and the latest answers are one step away.
  The chat header has a **Questions** button with a count, just before the inspector, in the
  agent's own chat only. It shows the count only while there are open questions, and opens a
  panel (a sheet on a phone) with the open questions first and the latest answers under them.
  There is no strip above the composer: that space holds the question and approval cards and
  the queued messages. Agreed with the chat-layout work (P39.15 to P39.17), and built on its
  header in #1409.
- **No secrets in answers.** An answer or reply that looks like a secret, a login code or a
  token is refused, as personal memory facts are, and the agent's rules say to point to
  the hub secret instead.

### Write-back to the tracker

When a task is **done** (its evidence checked), herder updates each ref marked **completes**:

- **Basecamp:** it completes the to-do. **Jira:** it moves the issue to its done status. It
  then adds one short comment from a fixed template (below).
- Only on a verified done: never on dropped, stalled or blocked. It needs a checked merged
  `pr` or a `deploy` URL as evidence. At most once per task and ref, also across retries and
  restarts (states and retries under Settled in review).
- Not for a ref that is only related. When several tasks complete one item, only the last of
  them to be done writes back.
- Through the person's own tracker connection (P42's "your connection"), with its
  permissions. herder never uses the project connection for this.
- When it fails, when the person has no connection to that tracker, or when Jira's done
  transition is missing or ambiguous (none, or more than one into the done category), herder
  leaves the item alone and shows why on the task.
- The comment is the fixed template `Done: <link>`, with the checked PR's or the
  deploy's `https` URL. Nothing the agent wrote goes into it: no goal, result, session id,
  note or transcript text. A link on the hub's own public address (an artifact) is refused as
  a deploy URL.
- Tests use fake trackers only, never a real client's items.
- This replaces, for native tasks only, P42's rule that herder never completes a tracker
  item. P42's own runs keep their comments and hand-back.

### Migration

- A store migration adds the new columns. Existing entries keep their status, get empty
  `from`, `refs` and `evidence`, and their session becomes the first of their `sessions`.

### One list of tasks

- The Tasks screen (P42.8) becomes **one list**: the person's native tasks, plus tracker items
  that no task that is not dropped references as **completes**. A tracker item shows its
  source (Basecamp or Jira). One that a task completes shows only as that task's reference,
  never as a second row.
- **Start** on a tracker item: see "Start, with and without a personal agent" below.
- Each task shows its status, sessions, references, evidence, the message it came from, and,
  where set, stalled or a write-back that did not happen and why. There is no tick, drop or
  add in the app.
- **A redesign, not a section.** The owner found the current task views hard to work with.
  The screen is designed around what the person needs at a glance: needs my attention
  first, then being worked on, then waiting and on what. Finished is folded away.
- **Filters:** status, project, source (native, Basecamp, Jira) and assigned to me, plus text
  search. They combine, show counts, are easy to clear and are remembered between visits.
  Grouping and sorting are designed with them.
- **Rows:** title, state, project, source, session and PR state, and age.
- **Detail:** the origin message, references, evidence and what blocks the task, with one
  step to the session, PR or tracker item.
- It covers empty, loading, error and offline states, keyboard use on desktop, and a phone
  layout of its own. Where a task points to the personal agent, it uses the agent's mark
  from the sidebar and chat.
- A mockup with made-up data, desktop and phone, is approved by the owner before the UI is
  built.
- Mac, iPhone and Linux. The web is `todo` until P40 picks it up.

### Push

- The person gets a push notification when a task **stalls**, or becomes **blocked on them**:
  a question or decision of theirs, or an approval only they can give. One push per
  occurrence; it opens that task. No push for any other change.

### Settled in review

An independent review of this spec settled these. They override anything above that reads
otherwise.

**Older peers**
- `open` goes on the wire as status `active` plus `open: true`, so an older peer reads it as
  active. The old `session` field stays on the wire as the first of `sessions`.
- An older peer's edit of an open task turns it active, which is intended: it is being
  worked on.
- New peers always send `tasks: true` on an entry. When a put has no `tasks` mark (an older
  agent host or app), the hub keeps the stored new fields (`sessions` beyond the first,
  `from`, `refs`, `evidence`, `blocked_on`, `kind`, `answer`) and takes only the old ones from
  it. So an older peer never wipes them.
- `done` from an older peer passes the evidence check when its `prs` list holds a merged PR,
  which then becomes its evidence.

**Evidence is typed**
- Evidence is a list of `pr` (a URL), `deploy` (a URL), `answer` or `other` (text).
- The hub checks a `pr` that it tracks: it must be merged. A PR it does not track, and every
  other kind, is taken on trust.
- Write-back needs a checked merged `pr` or a `deploy` URL. A task whose only evidence is an
  answer or other text writes nothing to the tracker, and neither does a `question` task.
  When a done task with a **completes** ref writes nothing for this reason, the task says so
  ("not completed in Basecamp: no merged PR or deploy"), so the person sees the item is still
  open there.

**The write-back comment**
- The comment is a fixed template: `Done: <link>`, where the link is the checked
  PR's or the deploy's `https` URL. No goal or other text the agent wrote, no `herder://`,
  session or artifact link, and no answer text go into it. The PR itself says what was done. The comment names no product, since clients may read it.
- Each write-back has a state: pending, made, or failed with a reason. herder completes the
  item first and comments only when completing worked.
- A failure that may pass (unreachable, 5xx, rate limit) is retried up to 3 times within an
  hour, then shown as failed. A refusal (4xx, no connection, a missing or ambiguous Jira
  transition) is shown at once.
- A write-back still pending after a hub restart reads the item first: if it is already
  complete, it is recorded as made and no comment is posted. Posting at most once wins over
  posting at least once.
- **Shared items:** when several tasks complete one item, the last of them to finish as done
  writes back. Dropped tasks do not count as unfinished. If every other one is dropped, the
  done one writes back. If all are dropped, nothing is written.
- An item that a P42 run already wrote back to (posted its PR and handed back) gets no native
  write-back.

**The loop**
- The 15-minute timer starts at the later of the agent's last change to the task and the end
  of its last session.
- Only the agent's own changes reset the notes and clear `stalled`. The hub writing `stalled`
  or a write-back state changes nothing.
- A free-text wait gets a note every 24 hours, and stalls after 3 of them, like the others.
- The hub watches every session of a task that is open, active or blocked. This replaces
  P39.6a's "active or blocked entry" rule.
- The hub sees an answer only when it is given through Needs you or to a question the agent
  asked with its CLI's question prompt (the journal's `question_asked`, answered by id). An
  answer the person writes in the chat counts once the agent unblocks the task.
- The "blocked on you" push fires for `blocked_on` a question. A session's approval waiting on
  the person already reaches them through Needs you, as today.

**The list**
- A tracker row is hidden while a task that is not dropped references the item as
  **completes**. A related ref does not hide it.
- **Start** is the one way the person makes a task in the app.
- The hub decides the path inside `start_task`, so every client, older ones included, gets
  it. When the person has a running personal agent, it creates the native task and sends the
  agent a note about it. Otherwise it makes P42.6's hand run.
- The one list replaces P42.8's two sections and their grouping.

**Caps and store**
- The ledger cap rises from 500 to 2000 entries (`MAX_LEDGER_ENTRIES`). Nothing is pruned on
  its own.
- P43.2 keeps its note and backoff state in a hub-store table of its own, so that a restart
  sends no note twice.
- The web is `todo` under P40.15 (#1361).

### Start, with and without a personal agent

The owner decided:

- **With a personal agent:** Start on a tracker item creates a native task that completes
  the item and hands it to the agent. "With" means the hub's Personal agent integration is on
  and the person has an agent. An agent that is briefly away or being placed again still
  counts: the note about the new task waits on the hub, as notes do (P39.10).
- **Without one:** Start stays a P42.6 hand run, and P42's agent tasks stay hub runs. Each
  item shows as one row in the same list, with its run state, and only once, even when it is
  both assigned to the person and an agent task (P42.6's rule).
- Start works with the Personal agent integration off, and never switches it on.
- When the agent is turned on later, runs already started finish as they are and are not
  duplicated as native tasks.
- **The reply:** `start_task` always answers `task`, a `TrackerTask`, so older apps keep
  reading it. On the agent path its state is `queued` and its new `entry_id` (with
  `#[serde(default)]`, in P43.1) names the native task.
- **No duplicates:** `start_task` is refused with `conflict` while a task that is not dropped
  completes the item, as P42.6 refuses one with a run going. Older apps, which still list the
  item, get the same refusal.
- While a native task that completes an item is open, active or blocked, `list_tasks` reports
  the item as `running` with that task's `entry_id`, so older apps show it as under way, not
  startable.
- The hub makes the choice in one place, in `start_task` (built in P43.2), so it is easy to
  change. The apps show the row that comes back.

## Work items

| Item | Scope |
| --- | --- |
| [P43.1 · [CONTRACT] Tasks in the ledger](https://github.com/herder-sh/herder/issues/1380) | `LedgerEntrySpec` gains `sessions`, `from`, `refs` (tracker item or URL, completes or related), typed `evidence`, `blocked_on` (session, question, PR or text), `kind` (work, question), `answer`, the `tasks` mark and status `open` (on the wire `active` plus `open: true`). `TrackerTask` gains `entry_id`. `LedgerEntry` gains `stalled`, per-ref write-back state (pending, made, failed), `answered_at` and `seen_at`. Commands `mark_task_seen` and `reply_to_task`. Cap 2000. All compatible with older peers. Hub store migration and the write-back record. |
| [P43.2 · The hub keeps the agent on its tasks](https://github.com/herder-sh/herder/issues/1381) | The uncovered-message note, the stalled-task notes with backoff (idle only when no session runs), the blocked wake-up including PR state changes, the rule to list a message's tasks back to the person, both notes hidden as agent notes, the done check, keeping new fields from older puts, question tasks and their answers, `reply_to_task` forwarding, refusing secret-looking answers, its own note-state table, `start_task`'s choice between a native task and a hand run, and the agent's rules and `ledger` tool text. |
| [P43.3 · Redesigned Tasks screen: one list with filters](https://github.com/herder-sh/herder/issues/1382) | An audit and an approved mockup first, then a redesigned Tasks screen with filters, on Mac, iPhone and Linux: native tasks and tracker items no task completes, Start (a native task with a personal agent, else P42.6's hand run), read-only for the person; question tasks with unread answers and the Answers filter, replying from Needs you, and the Questions button in the agent's chat header, with their `docs/screens.toml` entries. |
| [P43.4 · Write-back to trackers and task pushes](https://github.com/herder-sh/herder/issues/1395) | Completing and commenting on **completes** refs on verified done, once, through the person's connection; the stall and blocked-on-you pushes. |
