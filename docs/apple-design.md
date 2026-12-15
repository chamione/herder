# herder Mac and iOS design

Status: the spec for the Apple apps (P7.20), written against the apps as they are on `main`
after P7.19. One SwiftUI codebase, `apple/HerderKit`, runs on the Mac, the iPad and the iPhone.
This spec says how each screen lays out per size class, so the phone stops drifting from the
Mac. It keeps the visual style: the dark, T3-like palette in `Design/Theme.swift` stays.

[`docs/tui-design.md`](tui-design.md) is the TUI's spec. Where the two overlap they use the
same concepts and names: machines, projects, sessions, children, needs you, the state glyph set,
approvals and questions, PRs, terminals. Where the apps differ from the TUI, this spec says so.

Every rule names the HerderKit type that implements it. A rule the code does not follow yet is
listed in §10 with its follow-up todo.

**Reading guide (about 10 minutes):** §1 for the decisions, §3 for the layouts, and the
screenshots in [`docs/screenshots/p7-20`](screenshots/p7-20).

---

## 1. Decisions at a glance

1. **One information architecture everywhere.** Board, Projects, Usage, Skills,
   Hub (machines, with a hub inside, and people), Bots under Chats, a session, and settings sheets. The Mac, the iPad and the iPhone show the
   same sections with the same names; only the navigation chrome changes (§3).
2. **Three layouts, chosen by width, not by device.** `FleetView` picks the layout from the
   horizontal size class; `ListAndSession` picks list-beside-session from the pane's width.
   - **Regular** (Mac window, iPad full screen or wide split): sidebar, list pane, session.
   - **Narrow regular** (a Mac window or iPad pane under 820 pt of content): sidebar, then the
     list *or* the session with a Back button.
   - **Compact** (iPhone, iPad slide-over and narrow split): a tab bar and navigation stacks;
     a session is pushed full screen.
3. **The session view is the same view everywhere** (`SessionView`): header, transcript, pinned
   request, composer. Only its secondary panes move: beside the chat on regular width, in a
   sheet on compact width (§6).
4. **Nothing is ever wider than the screen.** No fixed width over 320 pt on iOS outside a
   regular-width branch; content columns cap at 760 pt and centre (§5.2).
   `ContentWidthUITests` walks the demo's tabs, Hub pages, a sheet and a session on an iPhone
   at XXXL Dynamic Type and fails on anything past the screen's edge; the apple workflow
   uploads the screens it draws (`ios-screens-*`).
5. **Lists put live work first.** Needs you, then running, then idle; archived sessions go in a
   collapsed **Archived** group at the end; children sit under their parent (§4.7).
6. **State is a glyph plus a colour, never colour alone** (`StatusGlyph`), the same set on every
   row, header and card, as in the TUI.
7. **Touch is first-class on iOS.** 44 pt hit areas on iOS and iPadOS; the Mac keeps its
   denser 28–34 pt controls (§7).
8. **Dark only for now.** `HerderScene` forces `.dark`; the light e-ink palette in `Theme`
   stays defined for later.

---

## 2. Information architecture

### 2.1 Sections and their TUI names

| app section | what it holds | TUI equivalent | component |
|---|---|---|---|
| **Board** | every open task tree across all machines, by day, cleared by archiving | board | `BoardView` |
| **Projects** | every project with its sessions, children under parents | sidebar *projects* tree | `ProjectsView` (iPhone), `ProjectSessions` (Mac/iPad) |
| **Usage** | tokens and API-equivalent dollars over a period, per account and model | — | `UsageView` |
| **Skills** | the skill library on every machine, and a session's project skills | — | `SkillsView` |
| **Hub** | what needs you, each with its fix; the hub with the machines that sync to it; your devices; the people | fleet + accounts | `HubView` |
| a hub's page (inside Hub) | a hub's hosts, how current each is, and its secrets | fleet, host grouping | `HubPage` |
| **Session** | one session: transcript, request, composer | session pane, chat tab | `SessionView` |
| Terminal | owner-only shells in the session's worktree | term tab | `TerminalPane` |
| **Bots** (under Chats) | the bots' conversations, a section a bot, apart from your own chats; their settings one step in | — | `BotSessions`, `BotSettingsView` |
| Inspector | the session's events and stats | details panel | `SessionInspector` |
| Settings | per machine and per project, as sheets | dialogs | `MachineSettingsSheet`, `ProjectSettingsSheet` |
| New session | pick a project, then an empty chat whose first message creates it | `n` dialog | `ProjectPicker`, `DraftSessionView` |

There is no app-wide settings screen: herder's settings belong to a machine or a project, so
they open from that machine's or project's row (`SidebarRow`'s gear, `MachineCard`'s gear,
the project header's gear).

### 2.2 Names in the UI

- Sections are written in title case in the chrome ("Add Account", "New Session") and as
  `SectionHeading` capitals inside panes ("NEEDS YOU 2", "ACTIVE", "RECENT", "ARCHIVED").
- The product is always lowercase `herder`.
- A session is named by its title; its branch shows in monospace (`Theme.monoSmall`) as a
  secondary line, never instead of the title.
- A child session is "Agent of ‹parent›" (`ChildBanner`), as the TUI's task child.

---

## 3. Size classes and navigation

| | Mac window / iPad regular | narrow regular (< 820 pt content) | iPhone / compact |
|---|---|---|---|
| frame | `DesktopShell` | `DesktopShell` | `FleetView.tabs` |
| navigation | sidebar: rail (76 pt) or full (228 pt) | same | tab bar: Board · Chats · Projects · Hub |
| section switch | sidebar rows; the pane title's menu (`Switcher`) | same | tabs |
| list | 380 pt pane beside the session (`ListAndSession`) | full width until a session opens | full screen, `NavigationStack` |
| session | fills the rest | replaces the list, with **Back** | pushed; tab bar hidden |
| inspector | 300 pt side pane in the session | side pane | sheet (§6) |
| new session | `ProjectPicker` sheet, draft in the session pane | same | sheet, then the draft full screen (`fullScreenCover`) |
| object pages (§8.5) | the main area, under a back button at the top-left; ⌘[ goes back | same | pushed on the tab's stack |
| sheets | centred, 560 pt wide (`SheetScaffold`) | same | system sheet, full width |

Rules:

- **The size class decides, not the platform.** `FleetView` shows `tabs` when the horizontal
  size class is compact and `DesktopShell` otherwise, so an iPad in slide-over gets the iPhone
  layout. Code that differs per layout reads `horizontalSizeClass`, not `#if os(iOS)`, unless
  the difference is a platform API (AppKit text view, hover, keyboard shortcuts).
- **The sidebar** (`Sidebar`, `SidebarRail`) is grouped: what the user works on (Board, Chats, then Bots with a row per bot, §4.2.1), then **Workspace** (Providers, Skills, Hub; a hub's page opens inside Hub), then the
  projects, and at the foot, only when it is worth saying, the stalled-work line (`StalledWork`). It starts collapsed to
  the rail (`sidebarCollapsed`), which leaves the width to the session and lists the same
  things in the same order; ⇧⌘\ toggles it. The window's traffic lights sit in its top bar
  (`Sidebar.topBar`, 52 pt on the Mac).
- **A row shows only live state**: an amber count of what waits for the user, a blue count
  of what is running, nothing when quiet (`SidebarRow`). A project's state glyph, idle or
  done, is not shown there.
- **Projects are in the user's order** (`ProjectOrder`). Dragging a project onto another puts
  it in that one's place and switches the sort to Manual, the default; the ⇅ menu also sorts by
  Recent activity, Needs you first (waiting count, then running count, then recency) or Name.
  The sort and the manual order are saved per device (`projectSort`, `projectOrder`), and the
  pane title's `Switcher` lists projects in the same order. Projects with no activity for 30
  days (`ProjectGroup.quiet`) fold under "N more", unless one waits for the user or is open.
  The sessions no project holds yet stay last.
- **The machines are not in the chrome** (P26.7). The old footer, a dot per machine, "4
  machines · 1 offline" and a popover of each machine's state, told the user nothing they would
  act on: the dots and the count never change what you do, a laptop asleep is expected, each
  machine's state and its page are one click away in Hub, and the popover's "Open Hub"
  repeated the sidebar's row. So the foot of the sidebar is empty while all is well.
  It says one thing, in one quiet line, when it matters: a machine that open work runs on is
  offline (`StalledWork`). Open work is a session that was running, waiting for capacity or
  waiting for you when the machine was last heard from (`MachineSummary.openWork`; the
  client keeps a machine's sessions through a drop). The line is the offline mark
  (`ConnectionMark`) and the sentence, in the secondary colour: "devbox is offline · 2 sessions wait on it",
  or "2 machines are offline · 5 sessions wait on them". It opens the machine's page in Hub,
  or Hub when it names more than one. A machine still connecting, a hub, and a machine with
  nothing open say nothing. On the rail it is the mark alone, the line in its tooltip. On the
  iPhone the same line sits at the foot of the Board, over the tab bar, and opens the same
  page on the Hub tab; nothing shows there while all is well.
- **The list pane** is 380 pt (`ListAndSession`). ⌘\ hides it to give the session the whole
  width (`listHidden`); with no session open it always shows.
- **The pane header** (`Pane`) is a `PageHeader` (§8.4): the title (a menu of sections and
  projects, `Switcher`), the page's live status on its own line under it (shortened in a
  narrow pane to "1 needs you · 238 tasks", never cut), the pane's actions on the right as
  header controls (§8.4), then a search field where the pane lists sessions.
- **The tab bar** on compact width has the same sections as the sidebar: Board (badged with the
  request count), Chats (with Bots as its second switch), Projects, Hub (badged amber with what
  needs you). Skills, Providers and a hub's page show inside Hub. Each tab is its own `NavigationStack` (`boardPath`,
  `projectsPath`), so switching tabs keeps each tab's place.
- **A project reopens its last session** (`ProjectMemory`). Each project remembers, per
  device and by its id, the session last open *inside it*: selected in its pane on the Mac and
  iPad, or pushed from its screen on iPhone. A session opened anywhere else (the Board, Chats,
  a link, a notification) counts once it is viewed inside the project. Switching to the project
  opens that session beside its list, only if you left it less than 10 minutes ago
  (`ProjectMemory.window`), counted from when you stopped viewing it: for another session or
  section, another tab, or another app (the scene leaving `.active` on iPhone and iPad, the app
  going inactive on the Mac). Coming back later opens the project on its list. Coming back to
  the app, or to the Projects tab, closes a project's session left open longer than that, so the
  list shows rather than the old session; launching the app after quitting it is the same. The
  session is chosen, or closed, in the same state change that selects the project, tab or app
  (the sidebar's selection, the Projects tab's path, the tab bar's selection), never after its
  screen appears, so nothing pops up over the list. On iPhone a project's row sets the tab's
  whole path rather than push with a NavigationLink, so the session is pushed over the project's
  screen in that one change; Back returns to the list, and coming Back to the list does not push
  it again. A session gone or archived never reopens, and the project opens on its list.
- **Back always returns to where the user came from**: the stack's back button on iPhone,
  `ListAndSession`'s Back on narrow regular, `ChildBanner`'s Back (⌘[) from a child to its
  parent, a page's back button (`PageTrail`, ⌘[) to what it opened over.

Screenshots: `mac-home.png` (rail), `mac-sidebar-expanded.png`, `mac-narrow.png`,
`ios-home.png`; the stalled-work line in `stalled-work-mac.png`, `stalled-work-rail-mac.png`,
`stalled-work-none-mac.png` (all well: nothing)
and `stalled-work-iphone.png` (`StalledWorkScreenshotTests`).

---

## 4. Lists and sections

### 4.1 Board

The app opens on the Board (§4.8): it is the home screen.

### 4.2 Projects and Chats (`ProjectsView`, `ProjectSessions`)

A project's pane (Mac, iPad) or screen (iPhone), and Chats, list their tasks with the Board's
rows (`TaskListRow`, §4.8), filtered to the project: the state glyph, the title, an activity
line with the agents that unfold under it, and the age. The line names the branch, after the machine while the list's
sessions run on more than one machine (`ProjectSessions.spansMachines`), then what the task is
doing; a waiting dot replaces the old Needs you section.

- **Sections** come from the sort menu (`BoardSortMenu(BoardSort.sessions)`, kept in
  `sessionsSort`, apart from the Board's): Created, the default, a section a day of the top
  session's ULID, newest first; Recent, a section a day of last activity; Name, one untitled
  run by title.
- **Archived · N** ends the list, collapsed; it opens to the archived tasks, dimmed, their circle
  filled.
- **Archiving** works as on the Board: the circle, a swipe on iOS or the context menu archives
  the top session and so its tree, with the toast's Undo and ⌘Z.
- **Header:** the project's tile (`ProjectIcon`), name, and its live status rather than its
  machines (`ProjectSessions.status`): "1 waiting for you · 3 working · 156 sessions", after
  the rolled-up state glyph, with the sort menu, settings and New Session. The iPhone's Projects
  list says the same status under each project's name.

### 4.2.1 Bots (`BotSessions`)

A bot is a way into chat, so Bots lives with Chats, as its own section, never mixed into your
chats: on the Mac and iPad the sidebar's **Bots** row sits under Chats with a row per bot
under it; on the iPhone it is the second switch of the Chats tab (Mine · Bots). It lists the
conversations people started with the bots, a section a bot, newest created first (§4.7), not
by activity (§4.7's rows, the person and the
place in the activity line), counted by what waits for you.

Bots keeps the conversations; the bots themselves are managed in **Integrations** (§4.11), a
section of its own. A single bot's gear opens its page (`BotPage`) directly. **Add Bot** stays in the pane's header on the Mac. Screenshots:
`mac-bots.png`, `mac-bots-session.png`, `ios-bots.png` (`ScreenshotTests`).

### 4.3 Pull Requests

The apps have no Pull Requests section (unlike the TUI's prs view), and nothing counts PRs
across sessions. A session shows its PRs as text: the chip in its header (§5.1) and the badges
on its row.

### 4.4 Hub (`HubView`, `MachinesView`, `HubPage`)

Hub shows how your herder is put together, in the words herder.sh uses: your **devices**
(the apps) reach your **machines**, and the **hub** keeps what should outlive any one machine.
It is the sidebar's **Hub** row under Workspace and the iPhone's fourth tab, badged amber
with how many things need you (`HubCount`). Every element is something you act on or need to
understand your setup; what only diagnoses a machine is on that machine's page (§8.7).

Its header reads "2 need you" or "Everything is set up", and has one **Add** (`AddMenu`). Add is a native menu that asks one question in plain
words (`AddChoice`): **A device of yours** ("iPhone, iPad or Mac: signs in as you to every
machine", `AddDeviceSheet`, greyed until a machine knows this device as a person) or **A
machine** ("A computer or server that runs agents", Add a machine). It is the pane header's
primary button on the Mac and iPad, and the toolbar's + on iPhone. In order, the page has:

- **Needs you** (`NeedsYouSection`), only while something does: a card per item, its mark in
  amber, what happened in a line, and the one button that fixes it, beside the text on the Mac
  and under it on the iPhone (`NeedsYouCard`). Only real actions are here, and only they count
  in the badge (`HubProblem.found`): machines that still know you by an earlier setup
  (Approve…), machines you own that back up to no hub while you have one, so your other
  devices don't get them (Link, `Fleet.linkToHub`; Update for a herder too old to link), an
  account signed out on a machine you own (Sign In…, its Account page). A machine that is
  offline needs nothing.
- **Hub and machines** (`MachinesView`, from `SetupStructure`): the page's centre, drawn as
  the structure it is.
  - The **hub** is one card (`HubCard`): its name, whether this device is connected to it,
    and two lines. The first says how far it is reached and at which address, whatever
    exposes that address (a port forward, a reverse proxy, a tunnel, a VPN): "Reachable from
    anywhere, at hub.example.com", "Reachable over your VPN, at hub.tail1234.ts.net" or
    "Reachable on its network only" (`AddressScope`, by what its addresses name). The second
    says what it keeps, "Keeps copies of 7 sessions, your secrets and provider
    logins". It opens the hub's page. A hub your machines sync to that this device has not
    signed in to is the same card, saying who syncs to it, with **Sign In**.
  - The **machines that sync to it** hang under the card from a thin rail (`HubRail`), one
    row each (`MachineCard`): the name, "this Mac" on the one this app runs on, "Member"
    where you are not an owner, and how this device reaches it, said quietly with a small
    mark: its route when connected (green dot), **Local network**, **Tailscale**, **Tunnel**,
    **Internet** or **Through <hub>** (through the hub's relay; §5.9), **Connecting…**, **On another network** (the hub hears from it, this device does
    not) or **Offline** (a grey ring, never red: a laptop asleep is
    expected). With a hub, the route through it is the normal one and a machine's own address
    only a shortcut when it answers (decided 2026-12-15): a machine linked to the hub
    (`hub://` among its addresses) whose own addresses fail reads **Through <hub>** with a
    dashed ring while the hub hears from it or is connecting, never **On another network**,
    a Tailscale hint or its addresses' errors, and its page says "Connecting through <hub>…"
    with no Why. It is flagged, an amber ring and the reason, only when the hub route itself
    fails: "<hub> can’t reach it: <the hub's reason>", "Can’t reach <hub>", "Sign in to
    <hub> first". One its hub does not hear from is **Offline**, as without a hub. A machine
    with sessions running says "3 running". A row opens the machine's page.
  - **Other machines** follow, without the rail, with one line under them: they don't sync
    to the hub, and an owner turns it on from the machine's page.
  - With no hub, the section is **Machines**, and one line says what a hub would add, with
    **Add a hub…**.
- **Remote access** (`RemoteAccessSection`, §4.4.1): one row that says how this fleet is
  reached from outside home in one plain sentence, "Works from anywhere through herder’s VPN"
  when all is well, "Works only at home" when nothing does. It opens the Remote access page.
  With several hubs, a row per hub, its name leading ("draugelis-hub · Works only at home"),
  each opening that hub's page (`HubsRemoteAccessSection`). While an owner's hub runs no way in
  from outside and nothing else reaches the fleet (`FleetReach.onlyAtHome`), Needs you leads
  with "Your machines work only at home": "Away from home, herder connects through your
  router’s VPN. Scan the QR code your router shows for this device." and **Scan QR Code…**
  (Linux: **File or text…**, it has no QR reader). It opens `RemoteAccessSetupSheet` on
  `RouterVpnSetup`, the import of `OwnVpnFacts` with the scan first; once this device has an
  imported config the card goes, and the row says "Works from anywhere through your router’s
  VPN". herder's own VPN is the secondary link under it, "Or run herder’s own VPN on the
  hub…" (`RemoteAccessSetup`): the home's public address (an address in 100.64.0.0/10 is
  called out as CGNAT, pointing to Cloudflare), the router's UDP port forward with the hub's
  own port and home address, then **Turn On**, which turns herder's VPN on at the hub and uses
  it on this device.
- **Updates** (`UpdatesSection`), only while there are any: a quiet row each for a newer
  herder ("herder 0.21.0 is out", Update) and newer provider CLIs ("Claude and Codex have
  updates", Update All). In the direct-download Mac app, a newer app for this Mac is one more
  row (`AppUpdate`, from Sparkle's gentle reminders): "herder 0.29.0 for this Mac", **Update**
  (Sparkle's window for it), or **Restart to Update** once downloaded. A scheduled check shows it
  here rather than a window at launch; **herder › Check for Updates…** still opens Sparkle's
  window. An update never needs you, so it is not a card and not in the badge.
- **Your devices**: a row per Mac, iPhone and terminal signed in as you, this one marked
  "This device", each with how many machines it is on. The rows open the You page (§8.9),
  where passkeys, sign-out and recovery are.
- **People** (`PeopleSection`, `PeopleView`): one row per person, you first, with the line that
  says where they can do what ("Owner of every machine", "Owner on draugelis · member
  elsewhere") and a role menu: Owner on all my machines, Member on all my machines, Different
  per machine…. A row opens the person's sheet (`PersonSheet`): Owner on all, Member on all or
  Per machine, each machine's role under Per machine, their devices with Sign Out…, "This is
  me…" to fold a duplicate of you into you, and **Remove** at the bottom left. Every change
  is signed with your passkey (§8.4 Face ID). A machine's page opens its own people
  (`PeoplePage`), the same rows narrowed to it.

What Hub no longer shows, and where it is instead: a machine's address, round trip, CPU
load, CLI versions and account count (its page: the header, Connection, Provider CLIs,
Accounts); how far a machine's copy lags (the hub's page, with its "Why?"); your role on every
row (only "Member" is said, as it is what limits you); the You row (you are the first row of
People); machine and device counts in the header. The machines are a structure, not a
collection to sort, so they are not a `SortableTable` (§8.4). There is no who-can-do-what grid
and no "Add a device…" row at the foot of the machines.

On iPhone the page is the same, in one column, with "Everything is set up" at its top when
nothing needs you, and Skills and Providers are rows at its foot. Screenshots: `hub-mac.png`, `hub-iphone.png`, `hub-no-hub-iphone.png`,
`hub-person-mac.png`, `hub-needs-you-iphone.png` (`HubScreenshotTests`), `machines.png`,
`hub-page.png` (`MachinesScreenshotTests`), and the app's `mac-machines.png`,
`ios-machines.png`, `mac-person-sheet.png`, `ios-person-sheet.png` (`ScreenshotTests`).

The hub's page (`HubPage`) reads "Connected · backing up 2 hosts · last batch 3 min. ago".
Its owners get two tabs: **Overview** and **Secrets** (the sets, their grants and secrets, and the
recent access). Overview is a strip of quiet chips (sessions, with the per-state breakdown on
hover; idle; archived; size), then a hosts table: freshness, sessions and top projects.
Freshness (`Freshness`) is always relative on the hub's page: "✓ caught up" with the last
batch's age, or "6 h behind" with a "Why?" popover, when the host has been offline that long or
its last batch arrived that late (more than five minutes). The gear opens the hub's machine
page (connection, forget). Screenshots: `machines.png`, `hub-page.png` (HerderKit's
`MachinesScreenshotTests`).

A session a paired hub replicates is listed once (`Lists.shadowed`): from its own host while
that host is paired here and connected, else from the hub, read-only. Only the listed copy is
followed, so pairing a hub does not stream every session twice.

In `MachineSettingsSheet` an owner backs a connected machine up (`BackupField`): it shows
where the machine backs up (`get_hub_link`), backs it up to a connected hub this device owns
(`pair_hub_host` on the hub, then `link_hub` on the machine), or stops (`unlink_hub`,
then `revoke_hub_host` on the hub when it is paired here as its owner).

On a machine's page or Providers an owner adds an account (`AddAccountSheet`, §8.8);
**Log in on N machines** starts one login per machine in Activity (§4.9) and closes the sheet.
Each account opens its Account page (§8.6), where it is edited and signed in again.

Providers › **Update All**, a CLI's Install or Update, and **Install & Set Up** queue each job in
Activity with `Fleet.install`. The daemon checks the CLI's version again before it closes an
install's terminal, so the machine's versions are current when the job ends.

**Adding a device** (`AddDevice.swift`, P22.5, P28.15). Two halves of one flow, sharing the
per-machine rows and their marks. A device with machines offers **Add › A device of yours** in
Hub's header and on the You page's Devices (§8.9), once a machine knows it as a person
(`Fleet.canShare`). Its sheet (`AddDeviceSheet`) is one screen: "Waiting for your new device…",
and what to do there ("On the new device, open herder and choose Set up from my other device").
A request from a new Mac or iPhone nearby shows right under it (`NearbyRequestCard`): the name
the device gives itself, the six-digit code both screens show, and **Decline** or **Approve with
Face ID**; until one asks, a spinner says "Looking for new devices nearby…", then "Found ‹name›,
connecting…" once one is seen. A request that drops before it finishes (the device went away, or
did not ask within 10 s) shows "Lost ‹name›" with what to do, as a card that pops up too, closed
with **Done**; a radio that cannot run says why, with **Try Again**. Under it, the fallback, **Or scan
this code**: the `herder://fleet` link of `Client::share()`, which names you and your passkeys as
your connected machines list them, as a QR code (or why it could not make one), and one line: scan
it or copy the link, it holds names and addresses, not keys, and each machine still asks for your
passkey. The footer has **Copy Link** and **Done**. Opening it hears again a device Not now
put off. While herder is in the foreground with machines to share, a request also pops up on its
own (`NearbyPopup`: the same card, a bottom sheet at medium height on iPhone, a sheet over the
window on the Mac), one at a time, after any other sheet closes; closing it is **Not now**, which
ignores that device for ten minutes. In the background nothing listens.
Its wording never assumes which device is which: a Mac approves a new iPhone as an iPhone
approves a new Mac.

The other device takes the link from the camera, the scanner, a paste or an opened link, and
`JoinFleetSheet` (`FleetJoin`) opens on a progress bar, **Scan · Sign in · Done**, and "Sign in
to your 5 machines". Under **As**, a card names the person the link is from (`FleetJoin.person`):
only their passkeys may sign (`allowCredentials`), so Face ID offers only those. Rows are machine **names**,
the address only in secondary monospace text, one row per machine, the hub first
(`FleetJoin.machines`): a machine listed again, by its certificate or host id, is left out, and
on a Mac so is one named as this Mac that it does not have, its old self from before a reset.
The sharing device lists each machine once too (`Client::share`): the hub first, then the
machines that answer, then the rest by when the hub last heard from them; it leaves out one its
connected hub no longer lists and an offline one named as another. Every machine is reached first, before any Face
ID (`Fleet.reach` opens a sign-in connection and drops it): a green dot reads Ready, and one no
address answers says why at once, by the address it shows (its first but a route through a
hub): "Can't reach it: Tailscale may be off on this iPhone" for a Tailscale address
(100.64.0.0/10, fd7a:115c:a1e0::/48, `*.ts.net`), "it's on your home network" for a private
one, "may be on another network" otherwise, with its fix. When no machine answers, a warning
`Callout` over the list says it once, "This Mac can't reach your hub or machines. Join the Wi-Fi
they're on, or turn on Tailscale.", and each row only "Can't reach it". Once a WireGuard config
is imported, that line follows the tunnel instead: "Connecting through WireGuard…" while the
machines are reached through it, then "WireGuard is on but your router didn't answer: check the
VPN on your router." when none answered. A link's machine listed again by name at the same
address (an older sharer lists a reinstalled machine twice, with no host id) is one row, the
later; this Mac's old self is matched by its host name, computer name or model name ("MacBook
Air"), ignoring case, hyphens and `.local`. One **Try Again** under
the list tries every machine that needs you again. While a machine can't be reached, the step
offers the import of Remote access (`OwnVpnFacts`) under it, for a device away from home that
brought its router's config (a UniFi gateway's one-click VPN shows it as a QR code), with
**Scan QR Code…** as its button (`scanFirst`) and **File or Text…** beside it. The scanner is
the iPhone's camera, or on the Mac its camera read with Vision (`QRScanner`); a screenshot of the
code is read too (`QRImage`), chosen as a file, dropped on the section, or on the Mac pasted with
**Paste Image**. A code that holds a config is imported at once, with no step to confirm, and
once imported, every machine that needs you is tried again through it
(`FleetJoin.importWireGuard`). The client holds the config before any machine is saved, and a
sign-in from a link tries each home address through it too. Linux's Add a machine offers the
same once a machine can't be reached. One button, **Sign In with Face ID**, signs
in to every machine reached; Face ID still asks once per machine, as each asks its own challenge,
and the hint says so ("mini-k8s can wait"). Afterwards the title reads "Signed in to 3 of 5" and
each row that needs you gives its cause and fix inline, with the one **Try Again** under the
list: can't reach it; or refused with the reason the machine gives (`SignInRefusal`): "Knows you by another
passkey: Tomas in 1Password" (pick that one; the place comes from the passkey's AAGUID,
`passkeyStore`), "Ask Tomas to add you" (it knows nobody by this passkey; it names its owners,
or says to run `herder claim` when it has none to name), or "Face ID was skipped, try again"
(the password manager signed without user verification, which machines require). Any other
refusal shows the machine's error under a red ✗; amber `!` marks only what has a known fix.
Each such row also has its own **Try Again**, which tries that machine alone. The hub signs in
first; once it has, each machine behind it that could not be reached is tried again through
it. **Finish Later** closes with what is left named in the hint, and each machine left stays
on the Machines list (`UnsignedMachines`) with **Sign In** and why its last try failed, as does
every machine a hub you are on lists that this device is not on; once nothing
is left the title reads "This iPhone is on all 5 machines" and the bar reaches Done. Marks:
✓ green on it, `!` amber needs you, ✗ red unexplained, a spinner while reached or signing in,
a green dot ready.
With a hub in the link, the sheet shows the hub alone, with a button that says how many prompts come, "Sign in to your hub (Touch ID twice: your hub, then 3 machines through it)", until the hub can vouch for the device and one is enough (#1144); once on it, every other machine is signed in to through it in the background, with one more Face ID over a batch of their challenges, and any that fails shows on the Machines list with why and Try Again, never here (decided 2026-12-15). Without a hub, every machine shows: A machine reached only through the hub waits, neutral, with "Connects through your hub once you’re signed in to it", and is signed in to through the hub right after it, in the same pass. A reached machine reads "Waiting for you to sign in", and the button says what it does and how many prompts come: "Sign in to 3 machines (Touch ID once per machine: 3)". A machine that fails, or whose Face ID is closed, says so on its own row with its Try Again, and the rest go on. A machine that can't be reached says how its route failed, never a guess. A machine this device has
already shows "Already on this iPhone" and is never signed in again. A device with no machines
shows Welcome instead (§4.10), which signs in to the machines inside its own flow rather than in
`JoinFleetSheet`. `AddDeviceScreenshotTests` draws the device of yours waiting, and with a
request nearby, and the receiving side before Face ID, with what is left, and done.

**Inviting a teammate** (`InviteSheet.swift`, P22.8). People's **Invite a teammate…** opens Invite a
Teammate: an optional name (it only labels the link), Member or Owner as a segmented control with
its meaning in one line under it ("Drives sessions. Never gets a terminal."), and the machines as
a checklist under **All my machines**, every machine you own and is connected ticked, or only the
one whose People page it was opened from. Each daemon mints its own one-time invite (`invite`),
so the link covers the machines ticked now; the caption says a machine added later needs its own
invite. **Create Invite Link** asks each machine in turn, one Face ID each, and folds their
invites into one `herder://invite` link (`InviteLink`): `by` (you), `for`, `role`, then each
machine's `host`s, `fp`, `invite` and `name`. The link screen shows the QR code, "Member on 5
machines", "Works once · expires in 9:41" (the earliest machine's expiry) and the link in short
monospace, with **Copy Link** and **Share…** in the footer. A machine that did not mint is listed
under it in amber.

**Joining from an invite** (`JoinInvite.swift`). An opened `herder://invite` link
(`AppLink.invite`) opens `JoinInviteSheet` on any launch, the first included, skipping the
new-or-existing choice: Tomas's avatar, "Tomas invited you to herder", "As a member on 5
machines.", **Your name** (prefilled from `for`), a note that herder creates a passkey of that
name in Apple Passwords, the machines, and **Create Passkey and Join**. The first machine that
answers makes the passkey from its offer and takes it (`accept_invite` with `register`); each
other machine takes the same person by that passkey (`existing`), one Face ID each. A device
that already knows you joins with your passkey instead (**Join with Face ID**), so you stay one
person. Rows end Member/Owner ✓, already on this device, can't reach it (on Tailscale?), the
invite was used or has expired (ask Tomas for a new link), or the machine's error; **Try
Again** retries what is left, and **Start Using herder** closes it. `InviteScreenshotTests`
draws the form, the link, and joining before and after.

**Adding a machine** (`AddMachine.swift`, flow 3 of the onboarding design). Fleet's header
action, and Welcome's "Add another machine", open **Add a machine**: one sheet that runs
Install · Approve · Done under a `FlowProgress` bar (numbered circles joined by lines on the
Mac, a bar per step on the iPhone). It replaces Add to Fleet's device / machine / hub chooser,
the Claim your machines sheet that came up on launch and Fleet's claim banner.

- **Install** has three tabs (`MachineSource`): **Linux or Mac** (`curl -fsSL
  https://herder.sh/install | sh` then `herder service install`), **Kubernetes** (the hub of
  `deploy/hub.yaml`, then `herder claim` in its pod) and **Has herder** (`herder claim`), and on
  the Mac a fourth, **This Mac**, to run agents on the Mac itself (also Hub's Add › This Mac,
  offered until a machine reached on this Mac is listed). Each command prints the machine's
  `herder://own` link and its QR code. In Terminal at the Mac (not over SSH) it also opens the
  link with `open`, so the app, sandboxed and unable to install the service itself, gets the
  claim straight away: no QR, no iPhone, Touch ID on the Mac approves. While **This Mac** is up
  the sheet says "Waiting for herder on this Mac…" until the service answers on 127.0.0.1, then
  that it is running (and to run `herder claim` if the link didn't open). A machine claimed
  here is saved at 127.0.0.1 first, so it lists as This Mac. Every machine approved with your
  passkey, This Mac included, is linked to a hub you own as it is claimed, and trusts your other
  devices, which add it from the hub with nothing to do (herder-client-core,
  `docs/remote-access.md`, A new machine joins every device of yours). There is no loopback claim
  endpoint: any local account could read it, while `open` reaches only this GUI session. The Mac watches the
  clipboard and goes on as soon as a herder link is copied; the link can be pasted into the
  field too, and the hint says machines on Tailscale need Tailscale on this Mac. The iPhone's
  footer is **Scan the Code** (the camera takes the sheet's place) and **Paste a Link**. Below,
  "Or a hub your machines use" lists the hubs your machines back up to that this device has
  not signed in to (`UnpairedHub`), each with **Sign In**: a hub is added the way a machine
  is. A `herder://login` or `herder://fleet` link hands over to its own sheet, in this one's place.
- **Approve** names the machine ("Make gpu-box yours"), with its address and short fingerprint in
  secondary monospace and the code its terminal shows to compare. **As** shows the passkey that
  approves: your name as your machines list you, and where your passkeys are kept, by their
  AAGUID (`PasskeyHome`: "Your passkey in Apple Passwords"). **Approve with Face ID** (or Touch
  ID) is the one forward button, blue; **Not Mine** goes back to Install. On a device with no
  machines, "New to herder? Create a passkey" asks a name and makes the passkey as it approves.
- **Done** reads "gpu-box is yours · You’re its owner." It lists your devices: this one signed
  in, and your other Macs and iPhones, which join it by themselves. When you own a connected
  hub and the machine still backs up nowhere (claimed before), **Back up to herder-hub-0** is on, and links the machine at once (`pair_hub_host`, then `link_hub`);
  turning it off sets the link's backup and secrets off. The footer is **Start a Session on It**
  and **Done**.

Claim your machines (`ClaimSheet`), which moves machines that still know you by an old
per-machine user to your passkey and asks about the users nobody can place, no longer comes up
on launch and has no Fleet banner: it opens from People (`fleet.offerClaim`), the entry Hub's
Needs you takes over. A `herder://own` link opened from outside the app, and a hub set up from
a machine's Backup, still approve in `ApproveSheet`. `AddMachineScreenshotTests` draws Install,
Kubernetes, Approve, Done and a hub to sign in to (`mac-add-machine-*.png`, `mac-add-hub.png`).

### 4.4.1 Remote access (`FleetReach`, `RemoteAccessPage`, P26.18, P27.8, P28.9)

How this fleet is reached from outside home, and how to set that up, in one calm page: the one
place to pick and set up each way in ([remote-access.md](remote-access.md)). herder is married
to no vendor: every connection is end-to-end mutual TLS to the machine whatever carries it
([public-access.md](public-access.md)). The page says what each way in this device could use is
doing, from data it already has; sets up in a few taps the ones herder runs itself; and gives
short steps for the ones the owner runs. A way in not set up is a choice: never amber, never in
Needs you, never in the badge.

**States** (`FleetReach.State`), each a `RouteMark` beside the word that says it: **working**
(green dot), **set up, not seen working from outside yet** (grey dashed ring), **idle** (grey
dot: an imported WireGuard config no connection needs now), **not set up** (grey ring), and,
only for something set up so it cannot work, **won't work** (amber triangle).

**Ways in** (`WayIn`), each with one name used everywhere (page, Hub tab, route names):

| way in | read from | states |
|---|---|---|
| **Public address** | the hub's furthest-reaching address (`AddressScope.anywhere`, set under Public addresses, P26.1): a port forward, a TCP proxy or the owner's own tunnel; its proxy headers (P26.2) and check (`PublicCheck`, P26.3) | working while this device is connected through it, or once it was; won't work when the name resolves only to the LAN or to nothing; set up otherwise; not set up with none |
| **Tailscale** | every machine's addresses in Tailscale's ranges (100.64.0.0/10, fd7a:115c:a1e0::/48, `*.ts.net`), and whether its connection is over one now | working while a machine answers on it, or once one did; set up when none answered yet; not set up with none |
| **VPN app** (a router's WireGuard or OpenVPN server, through an app on this device) | a machine connected at a private IPv4 address on none of this device's networks, while this device has a tunnel interface outside Tailscale's range (`NetworkInterface`) | working while that holds, or once it did; otherwise "None seen" |
| **Your WireGuard** (imported configs, P27.3) | `Client::wireguard_tunnels` | working while a connection runs through one; idle once one is imported; not set up |
| **Hub WireGuard** (P27.4) | the hub's `get_remote_access` | working while this device's connection runs through it; set up when on and this device is enrolled; not set up otherwise |
| **Cloudflare** (the hub's managed tunnel, P27.6, and relay, P27.5) | each `RouteStatus` | up is working, setting up is unseen, failed is won't work; the failed one first, else the better |
| **Browser sign-in** (P28.7) | the hub's front door | working while signed in here; set up while it asks |

"Once it was" is this device's memory (`RemoteSightings`): when a way in last worked from
outside, so at home the page still says the VPN app worked yesterday. Nothing is probed.

**Per hub.** Remote access is a hub's: `Page.remoteAccess` carries the hub, and `FleetReach`
and `RemoteAccessReader` take it; with several hubs the page's title names it ("Remote access ·
draugelis-hub"). Imported configs and Tailscale are this device's and show on every hub's page.

**On the Hub tab** (`RemoteAccessSection`): a `SectionHeader` **Remote access** over one
`DataRow` (`RemoteAccessRow`): the overall `RouteMark`, `FleetReach.headline`, one plain
sentence ("Works from anywhere through herder’s VPN and Tailscale", "Set to work from anywhere
through herder’s VPN", "Works only at home"), and under it `FleetReach.detail`: what is wrong
or left ("Shows as working once this device uses it away from home"), empty when the headline
says it all. It opens the page. With several hubs (`HubsRemoteAccessSection`), a row per hub,
its name leading. A hub's own page has the same row.

**The page** (`RemoteAccessView`, a `DetailPage`), top to bottom:

1. **The header**: the title and `FleetReach.summary`, the headline and the detail, as its
   live status ("Works from anywhere through the hub’s public address and Tailscale"; "Works
   only at home. The hub's public address home.example.net doesn't reach it from outside."). Its one primary action,
   **Import WireGuard config…**, shows only while nothing reaches the fleet from outside; it
   opens Your WireGuard with its form.
2. A warning `Callout` with **Try Again** when the hub could not say what it sets up (a hub too
   old says "The hub's herder is too old for this. Update it from Hub › Updates.").
3. **Machines** (`MachineRoutesList`): a `DisclosureRow` per machine, its route in use and round
   trip ("Tailscale · 38 ms", "Offline", "· pinned to Home network"). Opened, its routes in the
   order they are tried, numbered, each named by what carries it (Local network, Your
   WireGuard, Tailscale, Internet, Hub WireGuard, Tunnel, Through ‹hub›, Cloudflare relay), its
   address in monospace, an **In use** badge, and a small menu: **Automatic**, **Use Only
   This** (pinned), **Don't Use** (drawn dimmed), Try Earlier and Try Later.
4. **Ways in**: a `DisclosureRow` per way in, the one that won't work first, then those that
   work, are set up, then not set up. Each says its state in a few words ("On 2 machines · 1
   answering", "1 config · up now", "Failed", "Not set up", "Needs a hub"; while the hub is
   asked "Checking…", offline "Hub offline"). One opens at a time. Opened: a sentence on what
   it is (only while not set up), its facts (a `KeyValueList`) and controls, and **How to set it
   up**, folded, with two or three numbered steps per option (not shown once it works):
   - *Public address*: Address, Check, Proxy headers for a tunnel's address, and **Open ‹hub›**,
     where addresses and headers are set. Steps: port forward, reverse proxy, your own
     Cloudflare Tunnel.
   - *Tailscale*: each machine with a Tailscale address ("Answers on it now", "Answered 3d
     ago"). *VPN app*: its home subnets.
   - *Your WireGuard* (`OwnVpnFacts`): a row per config, its status saying why when unused
     ("Not used: work-mbp is connected through Tailscale", with **Try It Now**), its removal
     in the row's menu; **Import WireGuard config…** opens Name and Config fields,
     **Scan QR Code…** (the camera, on iPhone and Mac; the primary button until there is text),
     **Choose File…** (a `.conf`, or a screenshot of its code), on the Mac **Paste Image**, and
     **Import**; a code scanned, or read from a screenshot chosen, dropped or pasted, imports at
     once; it fits a 320-point iPhone at large text.
   - *Hub WireGuard* (`HubWireGuardFacts`): read-only, "This device uses it away from home"
     (or "joins it on its next connection"; every device joins on its own); to an owner, the router's
     public name and port and the hub's UDP port (51900 by default) and **Turn On**; once on,
     **Change…** and **Turn Off…**.
   - *Cloudflare* (`CloudflareFacts`): Tunnel and Relay with their host or Cloudflare's
     message; to an owner **Set Up…** (account ID, API token kept on the hub as the secret
     `cloudflare/CLOUDFLARE_API_TOKEN`, never read back, tunnel hostname, Relay), then
     **Change…** and **Remove…**.
   - *Browser sign-in* (`FrontDoorFacts`): **Sign In…** while the login asks.

**Removals** each go through `DestructiveConfirmation`: a WireGuard config (from this device;
its private key is deleted; machines it carried reconnect another way), Hub WireGuard (on the
hub, for every device and machine that uses it; typed to confirm), Cloudflare (from the hub;
it deletes its tunnel and relay; the token stays), a public address (from the machine; devices
outside stop dialling it), and proxy headers (on this device).

The TUI's remote access screen (`w` in the fleet, `docs/tui-design.md` §2.6) sets up the same
options.

Screenshots (`RemoteAccessScreenshotTests`, each in dark and `-light`): `remote-access-hub-iphone`
and `-hub-none-iphone` (the Hub tab's row); `remote-access-mac` and `-iphone` (all set up, rows
closed); `remote-access-<way>-mac` and `-iphone` with Cloudflare, Your WireGuard, Public address,
Tailscale and Hub WireGuard opened; `remote-access-machine-iphone` (a machine's routes);
`remote-access-none-iphone`, `-none-mac` and `-import-iphone` (nothing set up, and its import
form); `remote-access-offers-hub-wireguard-iphone` and `-offers-cloudflare-iphone` (an owner,
nothing set up); `remote-access-problem-iphone`; `remote-access-your-wireguard-se` and
`-import-se` (320 points at accessibility text size, checked to fit);
`remote-access-public-addresses`; `remote-access-remove-config` and
`-turn-off-wireguard` (the confirmations).

### 4.4.2 Providers (`ProvidersView`, `ProvidersPage`, P26.26)

Providers reads at a glance: **Needs you** first (signed-out accounts, failed installs, each
with its fix), then **Accounts**, then **CLI versions**, herder's versions, MCP servers and the
week's models.

Accounts are grouped by provider (its mark, name and count), and within a provider by where
they live: **Hub logins · home-hub** (the hub's logins, shared by every host it serves, and the
hub's proxy) above **Machine logins** (each machine's own). A provider with no hub logins shows
its rows under its name alone. Each row is one login (`ProviderAccounts.Login`), never one per
machine: accounts signed in as one email are one row, whatever case a machine spells it in,
and a machine that has not probed its email yet joins it by the email-shaped label it was added
under (`ProviderAccounts.identity`). The row lists the login's machines by name.

- **Identity**: the email is the row's title, the display label beside it in tertiary when it
  says more, so two logins whose labels look alike ("Sam Secutity", "sam.security@…") read
  apart by email, or the same. A login without an email shows its label. The hub's proxy (an
  endpoint account on the hub's key) is **Hub proxy**: never its URL, never the label it was
  added under; its URL is on its Account page only. Another endpoint account shows its label and
  an Endpoint badge. Fallback logins carry a Fallback badge. The word "Vault" is never shown.
- **Columns** (wide): Account, Machines, Session left, Week left, 7 d cost, under one quiet
  header; narrow (iPhone, a narrow pane): the login, its label and machines under it, and its
  session window. A limit not reported is a blank cell, not "No limits reported"; a login
  signed out everywhere says Signed out.
- **Rename and remove from the list**: the row's context menu (Mac, and a long press on
  iPhone) has Open, Rename… and Remove…; on iPhone a trailing swipe has Remove and Rename. The
  rules are #734's: only an owner sees them. A machine's login is renamed on every connected
  machine the user owns, and removed from one machine at a time: the confirmation asks which
  when it is on several, and says the login stays in its config directory. One of the hub's
  logins is renamed and removed in place, on the hub, as its Logins tab does (`LoginChanges`,
  `HubLogins.remove(named:)`), for the hub's owners only. The hub's proxy is removed like a
  machine's login, and has no label to rename. A refusal shows above the page.
- **Not on every machine** is one quiet line under the accounts, "3 accounts aren't on every
  machine · Set Up…", the machines on hover; Set Up… opens `SetUpSheet`.

On iPhone the page is a `List`, so each account row swipes; on the Mac it stacks in a scroll
view. Screenshots: `providers-tidy-mac.png`, `providers-tidy-iphone.png` (the fleet the todo
describes, `ProvidersTidyScreenshotTests`), `providers.png`, `providers-380.png`.

### 4.5 Usage (`UsageView`)

Modelled on T3 Code's Usage page. A period picker (24h, 7d, 30d, month to date) and a machine
filter, all machines added up by default (`UsageReport`, from each connected machine's
`get_usage_summary`; a hub is not asked). Then the totals as tiles: API-equivalent cost
("≈" and "partly estimated" when herder priced some of it), tokens, cache savings (the share of
input read from the prompt cache), input, output, cache read and write. Then one card per
account, costliest first: provider, tokens and dollars for the period, and what is left of its
plan's session and weekly windows with their reset (`UsageBar`, the windows Fleet shows).
Last, a by-model table of turns, tokens and dollars. It fills the width on the Mac, like
Fleet; on iPhone it is the Usage tab. Screenshots are still to come, in `docs/screenshots/p11-4`.

### 4.6 Skills (`SkillsView`)

Mockups §8. The header says how the library stands ("14 in library · synced from git · 1 machine
behind", `SkillLibrary.status`), with **Pull** once there is a repository, and **Import** and
**New Skill** (primary) for an owner (`SkillActions`; on iPhone, in the toolbar). Under it, three
tabs with their counts, each with an ⓘ that says where its skills come from:

- **Library** (`SkillLibrary`, from each machine's `skills_status`): a `SortableTable` with the
  skill and its description, the providers it reaches, one column per machine (a hub keeps no
  library) and the skill's menu (Edit, Delete). A machine's cell is the skill's switch there
  (`set_skill_enabled`); where the machine does not have the skill, an amber dot if the machine
  is behind, else a dash. Under the table, one line of sync health: the repository, then who is
  behind, cannot pull or is on another repository, with **Pull now**, else the commit every
  machine is at; a failed pull's error follows on its own line. A machine is behind when it is
  not at the commit most connected machines are at (`SkillLibrary.head`, the one pulled last
  between equals); the protocol has no commit counts. Without a repository, the line says the
  library is kept on each machine, with a git URL field and **Sync** (`set_skills_repo`, through
  one machine the user owns; the client sets it on the rest, and each pushes the skills it has)
  and the explanation in its ⓘ. A write then goes to every connected machine the user owns;
  with a repository it goes through one machine and the others pull.
- **Account**: the skills in each account's own folder (`~/.claude/skills`, with those Claude
  syncs from claude.ai), read-only, with the account and machine.
- **Project**: the skills checked in to a project's repository, read-only with their folder:
  the project of the session open beside the screen, or one picked from the menu above.

An empty tab says what it would list and where that comes from. **New Skill** and **Edit** open
`SkillEditorSheet` (name, description, instructions; editing replaces the skill's folder, since
the app cannot read a skill's files); **Import** opens `SkillImportSheet`: a folder picked on the
device, every file in it but the hidden ones, named after it (`SkillFolder`), or a git URL and a
folder in it. Both are `AppSheet`s; a refused change shows as a toast. Members see everything and
change nothing: the actions and menus are hidden, the switches disabled, and a line says why. It
fills the width on the Mac; on iPhone it opens from the foot of Hub. Screenshots:
`mac-skills.png`, `ios-skills.png` (`apple/ScreenshotTests`, against the demo fleet's library).

### 4.7 List rules (every session list)

- **Task lists:** the Board (§4.8), a project's list and Chats (§4.2) list top-level task
  trees, one `TaskListRow` each, sectioned a day each by the sort menu; a child has no row of its
  own, its parent's says "N agents" and it opens from the session (§5.6).
- **Archiving hides a session, never its live children:** each tree is built from all of a
  project's sessions before the list splits them. A tree with any session that is not archived
  is listed with the live ones, without its archived sessions, except an archived parent, which
  stays, dimmed, to lead its live children. A parent's child count counts all its children.
- **Archived last and collapsed:** a project's and Chats' archived tasks go in **Archived · N**
  at the end, collapsed; opening it shows them, dimmed, each archived child no live session
  hangs from as a tree of its own. Archived sessions with no project are not listed.
- **One task row:** `TaskListRow` in every task list: the state glyph, the title, a context
  (the Board's project, a project's machine and branch) · activity · "▸ N agents" line, and the
  age. A row opens its session into the selection on Mac and iPad, or pushes it on iPhone.
  `SessionRow` remains for the iPhone's Projects search results.
- **Created order by default, on every device:** a task list's sort starts at Created
  (`BoardSort.standard`), newest created first, on the Mac, iPad and iPhone alike, so a task
  keeps its place while its sessions work instead of jumping to the top with each turn; a sort
  the user picked stays, per device. The lists without a sort menu, Bots and the archived tasks,
  and the tasks within a Project section, are in created order too (`BoardSection.created`).
- **Search:** the pane's search field filters by title, branch, worktree, project, machine and
  PR number or title (`SessionSummary.matches`).

### 4.8 Board (`BoardView`, `Lists.board`)

A task list you clear by archiving. On iPhone, a connection line ("1 machine connected",
`ConnectionLine`) heads it; on the Mac and iPad the page header's status says "9 open · 3 working",
with the machines after it while one is not connected. With no machine paired it offers Add
Machine.

- **One list of top-level task trees,** sectioned by the day their top session was created
  (Today, Yesterday, then the date), newest first (`BoardSection`). The sort menu
  (`BoardSortMenu`, kept in `boardSort`) offers Created, by the top session's ULID, the default
  (§4.7); Recent, by the day of last activity (Earlier for a tree whose events have not loaded);
  and Project, a section a project, each newest created first. A child never
  is a task of its own: "▸ N agents" on its task's line unfolds its herder children and provider
  agents under the row, each with the tree line, its provider's mark, its title and its own
  state glyph; tapping one opens it (a provider agent as its page). Which tasks are unfolded is
  kept on the device (`UnfoldedTasks`).
- **Row** (`TaskListRow`, shared with §4.2): one leading glyph, the state; the title over the
  full width, two lines at most; under it `project ·` what the task is doing `· ▸ N agents`; the
  trailing column holds only the age of its last activity, which on the Mac gives way to the
  check that archives the task while the row is hovered or the keyboard's. The line truncates before the title does.
- **Three states** (`TaskState`), read from the tree's sessions only, never from a PR, CI or a
  review: working ◐ (`Theme.running`) while one runs or waits for capacity; waiting for you, a
  small amber dot, while one waits on an approval or a question or stopped on a failed turn, the
  line then saying what it waits for; idle ○ otherwise. There are no request cards on the Board:
  approvals and questions are answered in the session (§5.3); the sidebar's Board badge counts
  them.
- **Archiving completes a task:** the check on the Mac, E on the Mac, a swipe on iOS, or the context menu
  archives the top session, and with it the tree (the daemon archives children first). The row
  goes at once; the toast's Undo stays 5 s, and ⌘Z (the window's undo manager) undoes too.
  "Archived today · N" ends the list, with Show Archived listing the tasks archived today,
  newest created first, dimmed, their circle filled: it or a swipe brings one back.
- **Mac keyboard:** J and K move the highlighted row, Return opens it beside the list, E
  archives it; a legend under the list says so.
- **Search** keeps a tree when its top or any of its children matches.

### 4.9 Activity (`Activity`, `ActivityChip`, `ActivityPanel`)

One place for everything long-running this device started: CLI installs and updates, account
logins and Log In Again. Starting one never opens a sheet. Jobs live
while the app runs (`Fleet.activity`), each in its own terminal on its machine, and run whether
their terminal is on screen or not.

- **Indicator.** On the Mac and iPad, `Pane` puts `ActivityChip` in the `PageHeader`, between
  the status and the actions: "Activity · N" (N jobs not ended) with a ring of the jobs done,
  amber while one needs the user; a ✓ (or a red ! after a failure) once all have ended. Hidden
  with no jobs. On the iPhone, `ActivityToolbarButton` in each tab's toolbar opens the same
  list as a sheet (`AppSheet.activity`).
- **List** (`ActivityList`): grouped as Needs you (a login waiting for its browser login), Running, Queued and Done (newest first). Each row: a title that says the
  outcome once ended ("Update Codex on work-mbp", "Updated Claude on work-mbp", "OpenCode on
  trash-can-01 failed"), a detail line (the versions, the step, or why it failed) and its
  action: **Open login** or **Retry**. **Clear finished** clears Done.
- **Detail** (`ActivityDetail`): the outcome chip, the warnings read out of the vendor's output
  (`VendorWarning`: a second, npm-installed Claude, with the command that removes it to copy),
  Cancel Login or Retry, the terminal and **Copy log** (`TerminalConnection.log`, the output
  without its escape sequences).
- **Queue** (`Activity.startable`): installs on the same machine run one at a time, as two
  package managers writing one prefix trip over each other; different machines run at once.
  Logins and sign-ins start at once: they wait on the user and would hold the queue.

Screenshots: [`screenshots/p14-6/activity.png`](screenshots/p14-6/activity.png)
(`ActivityScreenshotTests`); `mac-activity-queued.png`, `mac-activity-done.png`,
`mac-activity-detail.png`, `mac-activity-login.png`, `ios-activity-login.png` from
ScreenshotTests.

### 4.10 Welcome, the first launch (`WelcomeView`, P22.4)

A device with no machines shows Welcome full screen, in place of the tabs or the sidebar
(`FleetView` holds a `WelcomeFlow` while it is on). It asks one question and nothing else:

- **I’m new to herder**: three steps, under a progress bar (`WelcomeProgress`: You · Machine ·
  Approve), each with one forward button.
- **Set up from my other device**: nearby (P28.14). It says what to do on the other device
  ("Open herder on your iPhone or Mac nearby. It will ask you to approve."), then one status
  line per step (`NearbyJoin`): "Looking for your iPhone or Mac nearby…", "Found ‹name›.
  Connecting…", then the code to compare while you approve there. Nothing found in 15 s keeps
  looking and says what to check (herder open on the other device, Wi-Fi and Bluetooth, Local
  Network access); found but not connected in 10 s, gone mid-way, declined or failed each say
  which, with what to do and **Try Again**. Every step on both sides goes to the `nearby` log
  category (`Nearby.log`). Under the button, quietly, **Use a QR
  code or link instead**: the code your other device shows, scanned on iPhone (§4.4) or its link
  pasted on the Mac. Either way the machines it sends are signed in to right in Welcome (the
  sign-in step, `JoinFleetContent` with **Sign in with Face ID**, then **Done**), not in a sheet
  over it, so a returning person signs in with the passkey they have and never becomes a second
  person.
  On the direct-download Mac app (`ThisMacAgent.bundled`), **Done** goes on to one last step
  instead (`RunAgentsStep`), with nothing to choose: "Setting up this Mac" turns on the bundled
  LaunchAgent, waits for its daemon and approves its `herder claim` link with Touch ID, with one
  progress line, and a line with **Open System Settings** if macOS asks to allow herder in Login
  Items. The claim links this Mac to your hub and lets your other devices in. It ends on "You’re
  all set" and one quiet line, "This Mac runs agents too. You can turn it off on its page.", with
  **Done**. A failure says why, with **Try Again** and **Skip** (the switch stays in Add › This
  Mac). That Touch ID is the setup's second: the sign-in's assertion is bound to each machine it
  signs in to (P28.15), and this Mac's daemon only starts after it. The iPhone and the
  TestFlight Mac app have no such step.
- **Explore a demo**, quietly under the two. A teammate's invite line ("Got an invite from a
  teammate? Open it") shows once the app can open `herder://invite` links; `WelcomeView(invite:)`
  takes it.

The new path:

1. **You.** "What should we call you?" The name is asked once, here: it becomes the person on
   the machine and the label of the passkey, so a picker later shows the name, not "Owner".
   The passkey is made at Approve. "Already have a herder passkey? Use it instead" goes to the
   existing path.
2. **Machine.** "Install herder on a machine": the command to run, ready to copy, and where
   herder runs as rows: Linux or Mac (the install script and `herder service install`),
   Kubernetes or Docker (`herder claim` in the container), It already runs herder (`herder
   claim`). The iPhone scans the QR code it prints (**Scan the code**, or **Paste a link
   instead**); the Mac pastes the `herder://own` link (**Paste the link**). A terminal's
   `herder://login` link is refused with why; another device's `herder://fleet` code signs in
   to its machines instead, in Welcome's sign-in step. There is no "This Mac" choice: the app cannot
   install the daemon on the Mac it runs on yet.
3. **Approve.** "Make trash-can-01 yours": the machine by name with its address in monospace,
   the code its terminal shows, small, to compare; "You’ll sign in as" and the passkey card,
   the name and "New passkey · saved in Apple Passwords or your password manager". **Create
   Passkey and Approve** makes the passkey and claims the machine as a new person of that name
   (`Fleet.approve(_:with:newPasskey:)`, as `ApproveSheet`'s new-passkey path): one Face ID or
   Touch ID. Closing the prompt stays to try again; a refusal shows the machine's reason.
4. **Done.** "trash-can-01 is yours", where the passkey is kept, then one forward button,
   **Start a session** (New Session), with Add another machine, Use herder on your Mac/iPhone
   (Add a device) and Invite a teammate as rows.

On the iPhone, Back is a chevron at the top and the buttons dock at the bottom: the forward one
a 52 pt `Theme.accent` capsule. On the Mac the step sits in a 520 pt column with Back bottom
left and the forward button, filled `Theme.accent`, bottom right. A machine added another way
(an opened link, another device's code) ends Welcome, unless the new path is approving or done;
forgetting the last machine brings it back. `WelcomeScreenshotTests` draws every step on the Mac
and an iPhone (`welcome-<step>-<mac|iphone>.png`).

### 4.11 Integrations (`Integrations.swift`)

For anyone who owns a machine (`Fleet.showsIntegrations`), demo or not: an **Integrations** row
after Hub (Mac sidebar, rail and switcher), and a tab of its own on iPhone (`CompactTab.integrations`),
with a link in Hub's Workspace too. Integrations is not only bots: connected services and web
artifacts. One calm page, two sections, no filters:

- **Installed**: the fleet's Slack and Telegram bots (`InstalledBot`, from `FleetBots`), a row
  each with its logo tile, name, kind, machine and people, and its connection's `StatusChip`. A
  row opens the bot's page (`BotPage`): its people, instructions and memory, what new threads
  run on, its channels, Remove. A bot the sidebar lists that this device can't manage (its
  machine offline, a member's, behind a hub, gone) has a row that says why and opens nothing; a
  machine that can't list its bots has a `BotsNote` line under them.
- **Available**: the catalog (`Integration.catalog`) as cards: logo tile, name, one line of what
  it does. Slack and Telegram have **Install**, which opens Add Bot (`AppSheet.addBot`) on that
  kind. **Web artifacts** has a row per hub this device owns, saying whether they are on, which
  opens their page (`WebArtifactsPage`). Every other entry says a quiet *Coming soon* and has
  no action.

The Mac pane's status line is `FleetBots.status`. Logos are in
`Resources/IntegrationLogos` (sources and licences in its NOTICE.md). Screenshots:
`integrations-*.png` (`IntegrationsScreenshotTests`), `ios-integrations*.png`
(`IntegrationsUITests`), `mac-integrations.png`, `ios-integrations.png` (`ScreenshotTests`).

---

## 5. Session (`SessionView`)

### 5.1 Header

From the top: a child's `ChildBanner` ("Agent of ‹parent›", Back), then the header. Both sit
in the session's column (`SessionColumn`, P16.4): their left edge on the transcript's, their
right edge on the composer's, at every width; in a narrow pane the transcript keeps
`Theme.paneMargin`. The header is at least `Theme.headerHeight`, its title on the line of the
list pane's title and the sidebar's top bar.

- **Left, stacked:** the title (`Theme.page`, as a `PageHeader`'s, two lines at most), the
  status line (`StatusGlyph` + state label + `· project · machine`, in `Theme.body`; while
  the machine's signal is not good, its mark and word after its name, and a tap opens its
  connection card, §5.9), the
  branch (monospace, one line, middle-truncated), and "Forked from …" when it is a fork. While
  the session's account is signed out, the amber "Needs sign-in" chip takes the state label's
  place on the status line; its Board row shows the waiting dot and "Claude account needs
  sign-in".
- **Right, one row of 32 pt buttons, each with a tooltip:** the PRs chip (when linked), then
  `HeaderButton`s: Terminal / Chat (owners only, ⌘\`), Find (⌘F), Inspector (ⓘ, ⌥⌘I), list
  toggle (Mac, ⌘\), and the ⋯ menu (Interrupt, Rename…, Archive). They are quiet: an icon in
  `Theme.secondary`, `Theme.raised` on hover and while their mode is on, all icons with
  tooltips, centred on the title's first line (`VerticalAlignment.titleLine`).
- **The PRs chip rolls up the session's tree** (`PRRollup`): its own PRs and every
  descendant's (children, grandchildren), a PR linked to two of them counted once. It is one
  button, never one per PR (a labelled `HeaderButton`): a single PR shows its number ("#181"), more show how many
  are open ("3 open"), or how many there are once none is ("16 PRs"); the tooltip has the
  whole count. It is a header control like the rest, borderless, its text tinted by `Urgency`:
  failing while an open one fails its checks, conflicts or has changes requested, running
  while any is open, done once one merged, else quiet. It opens the tree's PRs (`PRList`): a
  popover on the Mac and iPad, a sheet on a phone, grouped by session (a descendant's heading
  opens it), Open / All once both differ, a search past ten, merged and closed folded. A PR
  opens in the browser; its context menu copies its link or unlinks it; Link PR… links one.
- **On a phone** the navigation bar holds Back, the PRs chip (icon and count) and the ⋯ menu,
  which also has Terminal, Find and the inspector. The title, status line and branch sit under
  it at the full 375 pt: the title wraps to two lines, the status line and branch truncate
  rather than wrap; a child's left edge carries a 3 pt `Theme.child` bar.

### 5.2 Transcript

- The content column is at most 760 pt, centred, with 16 pt margins (`SessionView`'s
  `LazyVStack`), so it reads the same on a 27" display and fits a phone with no horizontal
  scroll. Nothing inside may force a width: code blocks and tables scroll horizontally inside
  their own box (`MarkdownText`, `MarkdownTable`, cells capped at 320 pt).
- User messages are right-aligned bubbles (`Theme.bubble`, 18 pt corners) with 48 pt of space
  on the left. Assistant text is unframed markdown. Tool calls group into one quiet card of
  one-line rows (`ToolGroup`, `ToolRow`), reasoning is one italic line, notices are rules across
  the column (`NoticeLine`), as the TUI renders them.
- The transcript follows new output from the bottom; scrolled up, it stays put and returns to
  where it was left (`TranscriptScroll`, `FollowsGrowth`).

Assistant passages use native text selection (`TranscriptText`). **Comment** appears after
mouse-up, below the selection's last line, in a SwiftUI overlay outside the text's clipping.
On Mac, **Session → Comment on Selection** (⇧⌘M) also opens the field; on iPhone, use the
selection menu. Pending passages have an underline so find and inline-code backgrounds
remain visible. Comments are removable composer chips, saved with the session's draft and
cleared on send. Quotes omit attachment placeholders, trim line endings, escape leading
quote markers, and preserve code in a fenced block. A blank line separates quote and comment.
Linux assistant labels offer **Comment on Selection** in their context menu, open a comment
field, and insert the same quoted prompt format before the existing composer text. Linux
has no pending comment chips or passage highlights: it inserts editable text directly into
the composer. The action is disabled while the bottom area shows a question or another panel.

### 5.2.1 Turn failures (`FailureCard`, P14.8)

A failed turn is one card with its fix, not a line per attempt. The card that stands sits at
the end of the transcript; the same failure again (same class, same summary) with no turn
completed between folds into it with "×N". Its actions are buttons in a row (`PillButton`):

- **Auth** (amber): "‹Provider› signed out the ‹account› account on ‹machine›", how many
  messages are held, then **Sign in again** (owners only; starts the login as an Activity job
  and reads "Signing in… see Activity" while it runs), **Continue on ‹account› account** when the
  provider has another logged-in account with room (the reactive-failover rule: an offer, never
  automatic), and **Details** (the raw message). While the account needs sign-in, the session's
  queue shows in the transcript as dimmed bubbles marked "held" (not in the `QueueTray`), and the
  composer says "Messages you send now wait with the others". Once the account works again, the
  card becomes the quiet line "Signed in again · resumed".
- **Usage limit** (amber): the reset time, **Wait** (the machine runs the turn again at the reset;
  the card gives way to a line saying so), **Continue on ‹account› account** (switches and sends
  the failed prompt there), Details. Without a retry waiting, **Retry** instead of Wait.
- **Transient and fatal** (vermilion): the error's first sentence, **Retry** (sends the failed
  prompt again) and **Details**.

A failure is over once a turn completes, the session switches account or provider, or another
failure follows; it then reads as a `NoticeLine`.

### 5.3 Requests

The oldest approval, else the oldest question, pins above the composer as a `RequestCard`
("+N more" when there are others), with large Deny / Allow or numbered choices (48 pt), as the
TUI pins its request panel. It never replaces the composer: a question can also be answered by
typing.

In the transcript, each question is a `QuestionRecord` card where it was asked: its text,
rendered as Markdown, with "Waiting for you" (accent border) until it is answered. After that,
the card lists the choices with what each means and checks the one picked, or shows the typed
answer. An approval stays a line across the transcript.

### 5.4 Composer and its toolbar (`ComposerBox`)

- A rounded box (22 pt corners, `Theme.surface`): the prompt on top (2–12 lines on iOS;
  `PromptEditor` on the Mac), then inside its bottom edge attach, the model menu
  (`ModelPicker`), dictation and the send button, which turns into stop while a turn runs with
  an empty prompt (`CircleButton`). The model's short name gets the row's spare width and
  truncates last. Permissions are the model menu's last section, not a control of their own
  in the row: they are set once and left. A dictation or attachment problem shows on a
  line of its own above the row, whole, in plain words.
- **Send waits for what is on its way.** Send or Return while dictating stops the recording; the
  button spins until the words are transcribed into the prompt, then it goes with its
  attachments. A photo or dropped image still loading is waited for the same way. If the
  transcription or the attachment fails, nothing is sent: the prompt stays, with the error.
- Under it, a footer bar (`FooterMenu`): machine, account, branch. A child session tints the box
  edge with `Theme.child`.
- The column is the transcript's plus 24 pt (784 pt), centred, 12 pt from the window edges.
- **Focus:** on the Mac the prompt is focused when a session opens. On iPhone it is not: the
  session opens on its transcript, and the keyboard appears when the user taps the prompt.
  Dragging the transcript dismisses the keyboard.
- Read-only sessions (moved, or on an offline host) show a lock line in its place.
- **Skill mentions:** `$` starting the prompt's last word opens a picker (`SkillPicker`) at the
  top of the box with the session's skills (`session_skills`; a draft offers the machine's enabled
  library skills and its account's own), names starting with what follows the `$` first, each
  with its description and Library, Project or Account. A bare `$` with no skills to pick says
  so, pointing to Skills. A click or Return picks one; it goes in as `$name `, the text the agent
  gets, which the adapters rewrite per provider. A mention shows as a chip with its description:
  inline on the Mac (`PromptEditor`, as images and pastes), and above the text on iOS
  (`SkillStrip`), whose text view keeps the mention as typed.

### 5.5 Queue (`QueueTray`)

Queued messages stack above the composer in run order, four rows visible (34 pt rows on the
Mac, 44 pt on iOS), each with send now, remove, and drag to reorder; swipe to remove on iOS.

### 5.6 Children

`ChildrenCard` in the transcript lists a parent's children with their state; tapping one opens
it (pushed on iPhone, in place on Mac/iPad). `ChildReportCard` shows a child's report back.

### 5.7 Terminal (`TerminalPane`)

Owners only, as in the TUI. Terminal replaces the transcript and composer inside the session
view, on every size class, with its shell tabs on top; Chat switches back. On iOS a key bar
(esc, ctrl, arrows) sits above the keyboard.

### 5.8 New session (`ProjectPicker`, `DraftSessionView`)

New Session opens the project picker: search, one row per project, then "Other repository…".
Picking one opens the draft, an empty chat with the composer preselected for that project's
machine, model and permission mode; the first message creates the session and the draft becomes
it. The draft shows in the session pane on Mac/iPad and full screen on iPhone.

Its machine menu lists every connected machine that is not a hub, not only those with a clone
of the project, so a machine just added runs a session at once. One without a clone says
"Clones it first": starting there clones the project's remote into the machine's projects
folder, then creates the session (`Fleet.start`). It cannot when the project has no remote
("No clone") or the user is not the machine's owner ("Owner only"). A clone refused for what
the machine lacks (`needs_developer_tools`, `needs_github`) shows under the composer as one
warning `Callout` with the need's line and fix, **Install** for Apple's developer tools, and
**Details** with the machine's own words; its toast says the same line.

Screenshots: `mac-session.png`, `mac-session-approval.png`, `mac-session-running.png`,
`mac-session-terminal.png`, `ios-session.png`, `ios-session-keyboard.png`,
`ios-session-approval.png`, `ios-session-running.png`, `ios-session-menu.png`.

### 5.9 Connection and delivery (`ConnectionCard`, P26.15)

The user checks in for a few minutes at a time, often on a slow network, and needs to know two
things without reading a dashboard: can I reach this machine, and did my message get there.
The rule is **quiet when all is well, a word when it is not, everything one tap away**.

**Signal** (`ConnectionSignal`, from the machine's state and its round trips): **good**,
**slow** (connected, 300 ms or more on average on this connection, when sending and streaming
lag), **connecting**, **offline**. Only the last three are ever shown unasked, each as a small
mark plus one word (`SignalLabel`): a dashed ring "Connecting…", a grey ring "Offline" (never
red: a laptop asleep is expected), an amber tortoise "Slow".

**Route** (`MachineRoute`, from `Machine::address`): what the connection in use goes over,
named by kind, then its transport: **Local network** (a private range, loopback, `.local`),
**Tailscale** (100.64.0.0/10, fd7a:115c:a1e0::/48, `*.ts.net`), **Tunnel** (a `wss://`
address), **Internet** (any other public address), **Through ‹hub›** (a `hub://` route,
relayed by the hub), **Your VPN** (a `wg://` route through a WireGuard config imported into
herder), **Hub WireGuard** (`wg://hub/…`, herder's WireGuard on the hub) or **Cloudflare relay**
(`relay+wss://`), as `route_kind` names them (P27.1). The transport follows after a dot, "Tailscale · WebSocket"; every
connection is WebSocket today, and QUIC (P26.9) adds its own word there, not a new place.

Where it shows:

- **Session header** (§5.1): the status line ends `· project · machine`. While the machine's
  signal is not good, its mark and word follow ("devbox ◌ Connecting…", "devbox ○ Offline",
  "devbox 🐢 Slow"); while it is good, nothing. The status line is a button: one tap opens the
  machine's **connection card**, a popover on the Mac and iPad, a medium sheet on a phone.
- **Catching up** (`CatchingUpMark`, P26.35): back after a drop, a session the machine lists
  events of that this device has yet to get (`SessionModel.catchingUp(to:)`: loaded, its last
  seq behind the listed head) ends its status line with a mini spinner and "Catching up…" in
  `Theme.secondary`, so the messages it missed arriving one by one read as a catch-up, not as
  news. A task row (and a `SessionRow`) still catching up has the mini spinner alone, by its
  age. Nothing else: no banner, no count. It shows once the session has been behind for a
  second (`CatchingUpMark.delay`), so the moment between the machine listing a new event and
  the event itself arriving never flickers, and goes the moment the session is current. Not
  while the transcript says "Loading earlier messages" (P26.14), which already says it, nor for
  a session not loaded yet, whose row shows what its machine lists.
- **A sent message** (`DeliveryLine`, under its bubble, which stays dimmed until the session
  takes it): nothing for the first second, as almost every message is delivered by then; then
  "Sending…" with a small spinner; **✓ Delivered** once the machine has it and until the
  session takes it; "Waiting for devbox: offline · sends when it is back" (or "connecting")
  while its machine is not connected; after 15 s (`Outgoing.overdue`, #654) "Not delivered yet"
  with the reason, in the failure colour; "Not sent: ‹reason›" with **Retry** when the machine
  refused it. Tapping the line opens the same connection card.
- **Hub's machine rows** (§4.4): a connected machine's word is its route's kind ("Tailscale",
  "Local network", "Tunnel", "Through herder-hub"), where it said "Direct".
- **Machine page** (§8.7): the Connection section opens with the card, always shown, above
  the addresses and the link's history.
- **The sidebar's and Board's foot** stay as P26.7 left them: only open work waiting on an
  offline machine is said there (`StalledWork`).

**The connection card** (`ConnectionCard`, from `ConnectionFacts`): the machine's name with its
mark and state, then label–value rows, each only when it has a value:

| row | example |
|---|---|
| Route | Tailscale · WebSocket |
| Address | devbox.tail1234.ts.net:7447 (monospace) |
| Round trip | 38 ms · 41 ms on average, then the verdict's advice when it is not good |
| Connected for / Last connected | 12 min / 3 min ago (from the connection log) |
| Reconnects | 2 since the app opened |
| Messages | 1 sending · 2 delivered, not started (this device's outbox for the machine) |
| Why | the last error, while offline (`ConnectionState.explain`) |

and, at its foot, **Machine Page**, where the addresses are. Screenshots (`ConnectionScreenshotTests`):
`connection-header-mac.png` (all well: nothing extra), `connection-offline-mac.png` and
`connection-offline-iphone.png` (an offline machine in the header and on a message),
`connection-card-mac.png`, `connection-card-iphone.png`, and `connection-delivery-mac.png`
(each delivery line).

---

## 6. Secondary panes, sheets and popovers

| pane | Mac / iPad regular | iPhone / compact | component |
|---|---|---|---|
| Inspector (events, stats) | 300 pt side pane right of the chat, toggled from the header | sheet, medium and large detents | `SessionInspector` |
| Terminal | replaces the transcript | replaces the transcript | `TerminalPane` |
| Model, account, machine, permissions | popover (340 pt) | popover (fits 375 pt) | `ModelPicker`, `FooterMenu` |
| ⋯ | menu | menu | SwiftUI `Menu` |
| New Session | sheet | sheet, full width | `ProjectPicker` |
| Machine, account, project settings, hub, sub-agent | page in the main area (§8.5) | pushed | `DetailPage`, `Page` |
| Add a machine, Add Account, Add Secret, New Skill, Import Skill, Add MCP Server, Fork | sheet, 560 pt (`SheetScaffold`) | system sheet, full width | `SheetScaffold` |
| Draft session | session pane | full screen | `DraftSessionView` |
| Activity (installs, logins, sign-ins) | popover (560 pt) from the header chip | sheet from the toolbar | `ActivityPanel` |
| Toasts (archived, undo) | bottom, centred capsule | same | `ToastView` |

Rules:

- **A side pane never takes width from a phone.** On compact width any pane that is a side pane
  on regular width opens as a sheet instead.
- **Fixed widths only on regular width.** A sheet or popover with a fixed width applies it
  under `#if os(macOS)` or a regular size class only (`SheetScaffold` does this already).
- **Every sheet uses `SheetScaffold`**: title and subtitle, a close button (Esc on the Mac),
  scrolling content, a footer with its one hint line (`hint`) and the primary action on the
  right (§8.8).
- **Sheets never open sheets.** A sheet is a short create flow or a confirmation. What it leads
  to replaces it (Set Up on Other Machines hands its login to Add Account in its place; the
  QR scanner takes Add a machine's place), or is a page. `NoNestedSheetsTests` fails on any view
  that draws a `SheetScaffold` and presents a sheet or a full-screen cover.

Screenshots: `mac-session-inspector.png`, `ios-session-inspector.png` (today's side pane on a
phone), `mac-new-session.png`, `ios-new-session.png`, `mac-machine-settings.png`,
`ios-machine-settings.png`.

---

## 7. Touch targets and input

- **iOS and iPadOS:** every tappable control has at least a 44 × 44 pt hit area. Visual size can
  be smaller (a 32 pt `HeaderLabel` with 6 pt of `contentShape` padding around it); hit size
  cannot. Already compliant: `ActionButton` (48), `ChoiceButton` (48), `InputBox` and
  `ChoiceChips` (44), the iOS `QueueTray` rows (44), `ListAndSession`'s Back (44).
- **Mac:** controls are 28–34 pt (`IconButton` 30, `HeaderLabel` 32, `SidebarRow` 34), with
  hover states, tooltips (`.help`) and a keyboard shortcut for every frequent action (§7.1).
- **Labels never wrap inside a button.** A labelled button that does not fit drops to its icon
  (`ViewThatFits`), keeping the label as its accessibility label.
- **Hover-only actions have a touch equivalent:** the archive button on hover (`SessionLink`) is
  a swipe and a context menu on iOS; the settings gear on hover (`SidebarRow`) also shows on the
  selected row, which is how iPad reaches it.
- **Every icon-only button has an accessibility label** (`IconButton.help`, `HeaderButton`).

### 7.1 Keyboard shortcuts (`Shortcut`, `Keymap`, `CheatSheet`, P26.24)

- **One list.** Every shortcut is a case of `Shortcut`, with its title, group (General, View,
  Go, Session, Artifacts) and default key. Nothing calls `.keyboardShortcut("x")` with a key of
  its own: a control takes `.keyboardShortcut(.find)` and its tooltip `.help("Find in the
  transcript", shortcut: .find)` (or `IconButton`'s and `CircleButton`'s `shortcut:`), which
  read `Keymap`, so a rebound key shows at once in the menu bar, the tooltips and the cheat sheet.
  A tooltip ends with the key in brackets, "Dictate, on this device (⇧⌘D)", and drops it when
  the key is cleared.
- **Defaults** are the keys the app had: ⌘N new session, ⌥⌘N new chat, ⌃⌥⌘D Speak to Chat,
  ⌘R reconnect, ⌘/ the cheat sheet, ⇧⌘\ sidebar, ⌘\ session list, ⌥⌘I events, ⌘1–⌘6 the
  sections, ⌘[ back, ⇧⌘D dictate, ⌘↩ send, ⌘F find, ⌘G and ⇧⌘G next and previous match, ⌘\`
  terminal; in the artifact viewer ⌘[ and ⌘] step, ⌘9 fit width, ⌘- ⌘0 ⌘= zoom, ⌘S save.
  ⌘/ clashes with nothing on the Mac or iPad (⇧⌘/ is the system's Help search).
- **Settings → Shortcuts (Mac)** lists them by group in a grouped form, each with a recorder
  (KeyboardShortcuts) and a reset arrow, and Restore Defaults at the end. A key another
  shortcut has where both can be pressed is refused, naming it; the viewer's keys may repeat
  the window's. While a recorder listens, the app's keys step aside. The typing and list keys
  (Return, ⇧Return, Tab in the composer; J, K, Return, E and ⌘Z on the Board) are listed under
  them as fixed.
- **The cheat sheet** (⌘/, or Help → Keyboard Shortcuts) is a card over a dimmed window: two
  columns of groups, each row a title and its key in a quiet cap (`KeyCaps`), a dash for a
  cleared key. Esc, a click outside or ⌘/ again closes it. On iPad the You page has a Keyboard
  Shortcuts row that opens it; iPad keys are the defaults and are not rebound.
- **Speak to Chat** (⌃⌥⌘D) works with herder in the background: it brings herder forward and,
  with a session or a draft on show, starts or stops dictation in its composer; only with none
  open does it start a new chat, listening. Pressed again it stops.

---

## 8. Design tokens (`Design/`)

### 8.1–8.3 Tokens and components

The design system (DS.1) is specified in
[`apple/HerderKit/DESIGN.md`](../apple/HerderKit/DESIGN.md): principles, colour roles for
light and dark, the type, spacing, radius, height and motion scales, every component with its
do and don't, and the checklist for moving a screen onto it. `DesignGallery` draws them all;
`DesignGalleryScreenshotTests` renders it light and dark at a Mac's and an iPhone's width.
`StatusGlyph`, `PRBadge`, `UsageBar`, `SessionRow`, `RequestCard`, `ProjectIcon`,
`ProviderLogo`, `FlowProgress` and `SessionColumn` keep their rules below and in their files.

### 8.4 Design system (P14.2)

The rules every screen follows from P14 on, and the component that carries each. A screen todo
adopts them; nothing new is drawn by hand where a component exists. `DesignGallery` draws them all (DESIGN.md).

- **The header says what is true now** (`PageHeader`, which `Pane` draws). A title at the page
  size, a live status sentence built from the page's state ("9 open · 3 working"), then the
  page's actions, the main one `PaneButton(prominent: true)`. No subtitle explains what the
  page is for: that goes in the empty state or an ⓘ (`InfoButton`). The Activity chip (§4.9)
  sits between the status and the actions.
- **One header control** (`HeaderButton`, `HeaderLabel`, `headerControl`). Every control in a
  page, pane or session header is 32 pt high, 4 pt apart, centred on the title's first line:
  quiet and borderless, tinted only by state (a PR's urgency, a job needing you), `Theme.raised`
  on hover or while its mode is on. A narrow header shows icons alone; a wide one may label
  them, the page's main action in the primary fill (`PaneButton(prominent:)`).
- **Show signal, hide zeros** (`SignalStrip`). A chip per state that is non-zero, coloured by
  its `Urgency`: needs you (amber), failing (red), running (blue), done (green), quiet (grey).
  A chip filters the page to its state; the chosen one clears the filter. With every count
  zero the strip takes no room. Totals go at the bottom or on hover, not in the strip.
- **Three surfaces.** The canvas (`Theme.background`) under every page; a section is a
  `SectionHeading` over rows split by hairlines, with no box; the raised surface
  (`Theme.raised`) for a row's hover and selection and a settings group. A card
  (`Card`, `RequestCard`) only for an object you act on: a request, a machine in its detail page.
- **Settings are rows** (`SettingsList`, `SettingRow`). Grouped under a heading in an inset
  box, with a caption under it when the group needs one; the label on the left with at most
  one line of hint, the control on the right. Longer help goes behind the ⓘ
  (`SettingRow(help:)`).
- **One settings pattern** (P16.28, `Design/SettingsList.swift`). What takes more than a
  control is a `SummaryRow`: an optional mark (an `Avatar`), the title, one line of summary in
  secondary text, the value and a chevron, or an accessory such as a role menu in the
  chevron's place. Clicking it opens a `DetailSheet`: the title with a monospaced id, a
  `SwitchRow` per switch with a sentence that says what it does, the destructive action bottom
  left and Done, in the action colour, bottom right. Its changes apply at once, as on the page.
  A group that grows ends in an `AddRow` ("+ Add person…"). Switches are the settings switch
  (`.toggleStyle(.settings)`): `Theme.success` green on, a clearly dark `Theme.switchOff`
  track off. `Theme.accent` blue is for primary sheet buttons, add rows and editable values;
  `Theme.danger` red for what removes or forgets, on its own page only; an `Avatar`'s fill
  comes from `Theme.avatars`, picked by FNV-1a of the person's id so it never changes.
- **Collections are tables** (`SortableTable`). Anything over about four items of one kind.
  A click on a column header sorts by it, again reverses it, and the sorted column shows an
  arrow. Each device keeps each table's sort (`table.<id>.sort` in its defaults). Text sorts as
  Finder does. Where order is personal, rows reorder by dragging instead.
- **Relative time** (`RelativeTime`). "3 min. ago", "yesterday", kept current, with the exact
  time on hover on the Mac and on a long press on iOS. No ISO timestamp reaches the UI.
  Monospace (`Theme.mono`) only for versions, branches, ids and code.
- **Type scale** (`Theme.page`, `.title`, `.body`, `.meta`): 20 page · 14 section and row
  title · 13 body · 11.5 meta (times, counts, hints) on the Mac; on iOS the nearest Dynamic
  Type styles (title 2, headline, subheadline, footnote).
- **One primary button style** (`HerderButtonStyle.primary`): the accent fill with white
  text. A page has one primary action; the rest are `.secondary`, `.ghost` or in a `MoreMenu`.
- **Amber means needs you** (`Theme.attention`), and warnings; blue (`Theme.accent`) means
  clickable or selected.
- **Every problem carries its fix.** Anything warning- or error-coloured has its action
  button beside it.

### 8.5 Detail pages (P14.9)

Objects get pages, actions get sheets. A machine, an account, a project's settings, a hub and
a provider's sub-agent are a `Page`. On the Mac and iPad a page opens over its section in the
main area (`PageStack` in `DesktopShell`), under a bar with a back button at the top-left that
names where it goes ("‹ Hub", ⌘[) and the page's name, as System Settings' toolbar
(`PageTrail`); choosing a section in the sidebar, even the one shown, closes its pages. On iPhone
the same page is pushed on the tab's `NavigationStack` (`NavRoute.page`). Views open and close
pages through the environment's `pages` (`PageNavigator`), so they need not know which.

Every page is a `DetailPage`, top to bottom:

- **Header**: the name, a `StatusChip` ("● Connected · 38 ms"), the live status sentence
  ("owner · 2 running"), the actions on the right.
- **Needs attention** (`NeedsAttention`, `AttentionRow`), only when something is wrong, each
  problem with its fix beside it.
- **Settings** in `SettingsList` groups.
- **About** (`AboutSection`): identifiers such as the fingerprint and host id, collapsed.
- **Danger zone** (`DangerZone`, `DangerButton`): what cannot be undone, asked about first.

Each part marked `detailSection(_:)` (the four above do it themselves) is listed in a section
index on the left of a page with four or more of them, on the Mac and iPad, which scrolls to it.
The index is quiet: the section being read sits on the raised surface, and Danger zone is no
louder than the rest. The page's column is at most `Theme.settingsWidth` (880 pt), centred in
the room beside the index. iPhone has no index.

Changes save as they are made: `Autosave` runs a row's save and its `SettingRow(saved:)` shows a
quiet "Saved" by the control for two seconds, or the error in the hint's place until the next
change. A Save button exists only in create sheets.

The pages' contents are today's settings, regrouped into this anatomy; P14.10–P14.14 redesign
each one (the machine page: §8.7). `DetailPageScreenshotTests` draws the scaffold
([`screenshots/p14-9/detail-page.png`](screenshots/p14-9/detail-page.png)); `DetailPage` has an
Xcode preview.

### 8.6 Account page (P14.11)

`AccountPage` is one login across the machines (`ProviderAccounts.Login`: the accounts with one
provider and email). Its header is the provider's mark, the email or label, a "Signed out" chip
when any machine reports the login signed out (`Account.needs_login`), and "Claude · work · on 2
machines · primary" (or "fallback", or "fallback on trash-can-01" when machines disagree); its
action sets the login up on the first owned machine that lacks it.

- **Limits**: the session and weekly windows as large "18% left" figures, coloured by headroom,
  over a bar and "resets 23:20 · in 2 h 10 min" (`WindowLeft.resetLine`).
- **Last 7 days**: the login's cost and tokens at API prices, with its limit hits and failovers.
- **Machines**: a table (a list on narrow widths) of `AccountMachine` rows: each account's
  machine, its login state (Signed in, Signed out → **Sign in again**, Not set up → **Set up**),
  config directory and open sessions. ⋯ signs in again at any time or changes the config
  directory. Sign in again runs the provider's own login in the account's config directory, as
  a job in Activity (§4.9).
- **Settings**: the display label and Rotation (Primary / Fallback), saved as they change to the
  login's account on every connected machine the user owns.
- **About**: the provider, the email and the account id on each machine.

- **Danger zone**: removing the login's account from a machine the user owns (#734); the same
  as Remove… on its row in Providers (§4.4.2).

The header names the login by its email, as Providers does; a hub login's label is its
subtitle, the hub's proxy is "Hub proxy". The plan and a 7-day sparkline are still to come: the
protocol has no plan and no daily usage. Screenshot:
[`screenshots/p14-11/account-page.png`](screenshots/p14-11/account-page.png)
(`AccountPageScreenshotTests`).

### 8.7 Machine page (P14.10)

`MachinePage`, top to bottom:

- **Header**: the name; the chip says how it is connected and, while connected, the last round
  trip ("Connected · 38 ms"); the status sentence is the user's role and how many sessions run.
  There is no Open Terminal yet: terminals open in a session's worktree only, and a machine
  terminal needs a protocol change.
- **Needs attention** (`MachineAttention`): first what the machine lacks to get a project's code
  (`Machine.needs`, `MachineNeeds.swift`), so a machine just set up says it before a session
  fails on it: "MacBookAir needs Apple’s developer tools to get projects" with **Install**, which
  shows Apple's installer on that Mac ("Finish the installer on MacBookAir, then try again."),
  "needs git" on another OS, and "can’t reach GitHub with SSH" with the plain fix (`gh auth
  login` there, or its SSH key on GitHub; public projects still clone over HTTPS). Then each
  account signed out there, with the sessions it holds up and since when, fixed by **Sign in again** (a relogin job in Activity); and the CLI
  updates herder can run there, fixed by **Update** / **Update both** / **Update all** (install
  jobs in Activity); and, as one row, the machine's own accounts its hub already provides
  (`Account.providedByHub`: an endpoint on the hub's own CLIProxyAPI, a login of an email the
  hub has a login of), "trash-can-01 has 3 accounts your hub already provides", their names
  under it (the hub's proxy as **Hub proxy**), fixed by **Use the Hub’s…**. Its confirmation
  (`DestructiveConfirmation`) names the accounts, says the Hub proxy is replaced by Hub (the
  same proxy, nothing to set up), that they go from this machine only, that running sessions
  keep going and their next turn moves to Hub or the hub login of the same email, and that each
  CLI's own login stays on the machine's disk; then `use_hub_accounts` removes them and points
  projects that default to one at Hub, or at the hub login of its email. Nothing is ever removed without it. Linux shows the
  same row in Hub's Needs you, as it has no machine-page attention section. Only the owner can
  fix them; a member sees no updates.
- **Accounts**: a row per account with what is left of its tightest limit as a bar, or "Signed
  out"; it opens the account's page, where its settings are edited; then **Add Account**. The
  logins the user's other machines have that this one lacks are optional, so they fold into one
  quiet row, "4 accounts on your other machines · Optional", that unfolds to each with **Set Up
  Here**; owners only. One of the hub's logins signed in as the same email counts as having it.
- **Provider CLIs**, **MCP servers**.
- **Capacity**: "Turns at once" as a stepper (`TurnLimitRow`), its hint the machine's memory and
  cores and about how many turns fit (`TurnLoad.fit`: a core and 2 GB a turn, a quarter of the
  cores left to the rest); running and waiting turns behind ⓘ.
- **Backup** (`BackupSection`, owners only): the hub it backs up to and how far that got
  ("Caught up · 3m ago"), **Stop…**, and the **Back up sessions** and **Secrets** switches. It
  shows where the machine
  last said it backs up (`Fleet.backupLinks`) while it asks again.
- **Connection**: the connection card (§5.9), the name on this device, and the addresses, which unfold to reorder, add,
  remove and connect through them, with the link's health since the app opened.
- **About** (fingerprint, host id), **Danger zone** (Forget).

Each section is one view listed once in `MachinePage.body`, so a new one (Bots, P15.8) is one
line there. `MachinePageScreenshotTests` draws an owner's page
([`screenshots/p14-10/machine-owner.png`](screenshots/p14-10/machine-owner.png)) and a
member's ([`screenshots/p14-10/machine-member.png`](screenshots/p14-10/machine-member.png)).
In the demo fleet the user is a member on `laptop`, and `devbox` backs up to a hub, so the
app's ScreenshotTests also shoot `mac-machine-backup` and `mac-machine-member`.

### 8.8 Create sheets (P14.17)

A create sheet is one sheet deep and short: its fields, each a label and a control with no hint
under it (an example goes in the placeholder), at most one line of hint beside the footer's one
primary button (`SheetScaffold(hint:)`), and no terminal. What it starts runs in Activity, and
the sheet closes. Add Account, Add Secret, New Skill, Import Skill, Add MCP Server, Import MCP
Servers and Add a machine follow it; Add a machine is a guided flow, with its progress and
one blue forward button per step.

**Add Account** (`AddAccountSheet`, `AddAccountForm`) adds one login on several machines at
once: the provider as tiles, a checklist of the machines (`AccountTarget`; every one it can be
added on starts ticked, or only the one it was opened from; a member's machine, one not
connected, or one without the provider's CLI is disabled with the reason, the last with
**Install** where herder can), and the label. **Log in on N machines** starts one login per
machine in Activity (`Fleet.addAccount(_:on:)`), each under the first id free there, named after
the label (`claude-work`, then `claude-work-2`), and closes. The config directory stays behind a
disclosure. `CreateSheetScreenshotTests` draws it
([`screenshots/p14-17/add-account.png`](screenshots/p14-17/add-account.png)).

The session's **Switch** sheet is gone: the composer's account menu (`FooterMenu`) lists every
account on the machine, the session's provider's first; another provider's account moves the
session onto its default model, and the model menu picks the model.

The account menu (and the model menu's Account section) has one row per login
(`SettingsOption.accounts`), grouped by provider under its mark: a machine's own login and a hub
login of the same email are one row, whichever is current, else whichever is not signed out
there. A row is named by its email, else its label; an account on an API server's key (an
endpoint account) says **API key** under it. On a machine linked to a hub whose CLIProxyAPI
holds logins, each provider the proxy serves has one automatic account, **Hub**
(`Account.hubProxy`): the hub's proxy, unpinned, so the proxy picks a login with room (fill-first,
session affinity, rebind on quota only). It has no config and no key a client sees. It comes
first, with a quiet subtitle, "3 accounts · picks one with room", then **Use a specific
account**, which unfolds to the hub's logins with their usage bars, to pin a session to one;
then the machine's own accounts. A session on Hub is labelled **Hub**: the machine cannot tell
which login the proxy used. No Hub or Fallback marks: when a provider has more than one row
that is not a hub login, one caption under the rows says "If an account hits its limit, the
session moves to the next." The footer chip names the account the same way. A new session's
draft follows its machine's accounts as they come (a hub's logins arrive once the machine has
fetched them), so a machine just set up starts on them; with none it says "<machine> has no
accounts yet." Unless the project names an account, a draft starts on Hub, else a hub login of
its provider, before any of the machine's own (`Fleet.pick`), as the machine itself picks and
fails over; the machine's own runs when picked, or when the hub has no login of that provider.
Hub has no account page and no row on Providers or the machine page: its logins are listed.

### 8.9 You page (P22.7)

`YouPage` replaces People › You: Hub's Your devices rows and your row in People open it
(`Page.you`). Top to bottom:

- **Header** (`YouHeader`): your avatar, name and what you are on the machines ("Owner of 5
  machines", "Owner of 3 machines · member of 2").
- **Passkeys**: one row per passkey of yours across the machines (`You`, merged by credential
  id): your name with where it is kept as a tag (Apple Passwords, 1Password…, from the AAGUID
  the machines keep, `PasskeyStore`; no tag when unknown), "Added Oct 3 · on 5 machines" ("on 3
  of 5" when some do not know it), and the one this device signs with (`ThisDevicePasskey`, the
  credential of its last assertion): a blue "This Mac uses it" tag on the Mac, "this iPhone uses
  it" in the summary on the iPhone. A row opens the passkey's sheet; **Add a passkey…** ends the
  group, with a caption saying what a passkey is.
- **Devices**: your Mac, iPhone and terminals, "On 5 of 5 machines · the Mac app" (the machines
  that list it among your devices, of those you are on) or "Signed in with `herder login` · 1
  machine", a "This device" tag on this one and **Sign out…** on the others, asked about first.
  Each Mac and iPhone is its own row, named as it calls itself (the apps send the device name in
  their client, `herder-macos/0.29.0 (Work MacBook Pro)`, and machines keep the latest). Under
  each app device, a switch per machine you are on, on where it is signed in: turning one off,
  asked first, signs the device out of that machine only (`RevokeDevice` there; for this device,
  it also forgets the machine). That is how a Mac becomes a workhorse that reaches no other
  machine. An off switch stays off. Turning it back on asks for your passkey and has that
  machine trust the device as your hub knows it (`trust_device`); the device then adds the
  machine from the hub and connects. A device your hub does not know keeps an off switch
  disabled. A new machine of yours is on for every device.
  **Add a device…** opens `AddDeviceSheet` while this device has machines to share.
- **Recovery**: one row, "If you lose your devices", opening the Recovery page.
- **This app** (`ThisAppSection`): **Share diagnostics**, and in the direct-download Mac app
  **Update automatically** (Sparkle's `automaticallyDownloadsUpdates`; it checks daily either way).

**A passkey's sheet** (`PasskeySheet`, a `DetailSheet`): "Tomas · 1Password", where it is saved,
when it was added, the machines that know it (each ✓), the credential id short and monospaced
last, and what still works once it is gone ("You'll still sign in with your Apple Passwords
passkey. Every machine forgets this one."). **Remove Passkey…** asks first, then removes it from
each machine with an assertion by a passkey that stays; a machine that knows you by it alone
keeps it, and the sheet says so. The last passkey has no Remove.

**Add a passkey** (`AddPasskeySheet`): two choices, in another password manager (the system's
passkey sheet, where you pick it) or on a security key, then **Create Passkey**. It adds the
passkey to every machine you are on, connected ones first, each row live: ✓ added, a spinner
while adding, a dashed ring for next, `!` with the reason where it failed. The first machine
makes it (your passkey approves, then the new one is created from that machine's registration);
the rest learn it from the first's listing, with an assertion by each passkey over their own
challenge. Until one assertion can cover many machines (a `[CONTRACT]` todo), Face ID asks per
machine. A failed machine is left for **Try Again**; closing Face ID stops; a failure after the
passkey was made stops too, rather than make another.

**Recovery** (`RecoveryPage`, `Page.recovery`): "You're covered" in green with "2 passkeys in 2
places, and 3 devices." once you have two passkeys, else a blue suggestion to add a second with
its **Add a passkey…** button; then the three cases: lost one device (sign it out from another),
lost every device (your passkey is synced: Get started › I already have a herder passkey, then
`herder claim`), and lost your passkeys too (`herder claim` on each machine, then remove the old
you). `YouScreenshotTests` draws the page, both sheets and Recovery, at the Mac's and the
iPhone's widths.

---

## 9. Screenshots

[`docs/screenshots/p7-20`](screenshots/p7-20) has every main screen as `main` draws it today,
against a fake daemon with sessions in every state: the Mac at 1432 × 859 pt (`mac-*.png`) and
an iPhone 18 Pro simulator (`ios-*.png`). They show today's state, including the gaps below; the
iPhone layout fixes land in P7.21.

| screen | Mac | iPhone |
|---|---|---|
| Board | `mac-home.png`, `mac-sidebar-expanded.png` | `ios-home.png` |
| Project / Projects | `mac-project.png` | `ios-projects.png` |
| Hub, machine settings | `mac-machines.png`, `mac-machine-settings.png` | `ios-machines.png`, `ios-machine-settings.png` |
| Session (idle, approval, running) | `mac-session.png`, `mac-session-approval.png`, `mac-session-running.png` | `ios-session.png`, `ios-session-keyboard.png`, `ios-session-approval.png`, `ios-session-running.png` |
| Session menu | — | `ios-session-menu.png` |
| **Bots** (under Chats) | the bots' conversations, a section a bot, apart from your own chats; their settings one step in | — | `BotSessions`, `BotSettingsView` |
| Inspector | `mac-session-inspector.png` | `ios-session-inspector.png` |
| Terminal | `mac-session-terminal.png` | — |
| New session | `mac-new-session.png` | `ios-new-session.png`, `ios-new-session-path.png` |
| Narrow window | `mac-narrow.png` | — |

`CatchingUpScreenshotTests` draws sessions catching up after a reconnect: the Mac's list pane
beside the open one (`catching-up-mac.png`) and that session at an iPhone's width
(`catching-up-iphone.png`).

`FailureCardScreenshotTests` draws the auth card, under the "Needs sign-in" chip and a held
message, at the Mac's transcript width and an iPhone's (`auth-card-mac.png`,
`auth-card-iphone.png`).

---

## 10. Where the apps differ today


None known: every gap found when this spec was written (P7.21–P7.27) is closed.
