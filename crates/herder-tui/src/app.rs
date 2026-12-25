//! The app state and its reducer: every input is a [`Msg`], [`App::update`] folds it in and
//! returns the [`Effect`]s the event loop must carry out. Nothing here does I/O, so tests drive
//! it with plain values.

use std::collections::{HashMap, HashSet};

use herder_client_core::{Machine, SessionUpdate};
use herder_protocol::{
    CommandBody, CommandResult, HostId, ProjectId, SessionHead, SessionId, SessionStatus, Timestamp,
};
use ratatui::crossterm::event::{KeyEvent, KeyEventKind, MouseEvent};

use crate::account_screen::AccountScreen;
use crate::action::{self, Action};
use crate::board::Board;
use crate::chat::{Chat, ChatAct};
use crate::compose::{Act, Compose, Origin};
use crate::fork::Fork;
use crate::inbox::Inbox;
use crate::machines::MachinePanel;
use crate::mouse::{Click, Hits};
use crate::nav::Layout;
use crate::projects::Grouping;
use crate::prs::Prs;
use crate::session::{Session, SessionKey};
use crate::switch::Switch;
use crate::terminal::{self, Picker};
use crate::ui::Ui;
use crate::ui::glyphs::Glyphs;
use crate::ui::theme::Theme;

/// An input to the app.
// `Sent` carries a daemon's answer, as large as its largest result (a passkey challenge with
// what a new passkey is created from). Messages pass one at a time through the app's channel,
// so the size costs nothing worth a box at every one of the many places that make one.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum Msg {
    /// A key was pressed.
    Key(KeyEvent),
    /// A click, a release or a wheel step: a tap or a swipe on a phone.
    Mouse(MouseEvent),
    /// The terminal changed size: the screen is repainted from scratch.
    Resize,
    /// The terminal got focus back, as a phone app brought to the front: the screen is
    /// repainted from scratch.
    Focus,
    /// The paired machines, as [`herder_client_core::Client::machines`] now lists them.
    Machines(Vec<Machine>),
    /// What changed in a subscribed session.
    Session {
        /// The session.
        key: SessionKey,
        /// The change.
        update: SessionUpdate,
    },
    /// Text was pasted.
    Paste(String),
    /// The daemon answered a command sent for `origin`; `Err` carries why it failed.
    Sent {
        /// What the command was sent for.
        origin: Origin,
        /// The daemon's answer.
        result: Result<CommandResult, String>,
    },
    /// Something to tell the user on the status line, such as a refused command.
    Notice(String),
    /// This device's WireGuard configs, as [`Effect::WireGuardTunnels`] asked.
    WireGuardTunnels(
        Result<Vec<herder_client_core::WireGuardTunnel>, String>,
        herder_client_core::GatewayState,
    ),
    /// The machine this terminal signs in to gave the login's code, for an app to approve.
    LoginCode(String),
    /// Signing in to a machine ended: the machine, or why it failed.
    SignedIn(Result<Box<Machine>, String>),
    /// A people command ended: what to say, with a link to copy, or why it failed.
    PersonDone(Result<(String, Option<String>), String>),
    /// An attached terminal gave the screen back.
    TerminalEnded(terminal::Ended),
    /// Time passed: an armed leader may lapse.
    Tick(std::time::Instant),
    /// An image for the prompt loaded, from an `@path` `word` of its text if any; or why it
    /// could not.
    Attached {
        /// The word it was named by, to take out of the text.
        word: Option<String>,
        /// The image, or why it could not be attached.
        result: Result<herder_protocol::Image, String>,
    },
    /// A folder's folders and images, as typed after an `@`.
    Listed {
        /// The folder, as typed.
        dir: String,
        /// Its entries.
        entries: Vec<crate::attach::Entry>,
    },
}

/// What to say when a terminal of this person asks for an approval `old` did not list: only
/// a client with a passkey is sent them.
fn newly_asked(old: &[Machine], new: &[Machine]) -> Option<String> {
    let known = |id: &str| {
        old.iter()
            .flat_map(|machine| &machine.approvals)
            .any(|request| request.request_id == id)
    };
    new.iter().find_map(|machine| {
        let request = machine
            .approvals
            .iter()
            .find(|request| !known(&request.request_id))?;
        Some(format!(
            "{} on {} asks: {}. /approve or /refuse",
            request.client, machine.name, request.action
        ))
    })
}

/// Something the event loop does for the app.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Leave the TUI.
    Quit,
    /// Reconnect every disconnected machine now.
    Wake,
    /// Send a command to a machine; its answer comes back as [`Msg::Sent`].
    Send {
        /// The machine.
        host_id: HostId,
        /// The command.
        command: CommandBody,
        /// What it is sent for.
        origin: Origin,
    },
    /// Do something with this terminal's passkey that an app's People screen does; its
    /// outcome comes back as [`Msg::PersonDone`].
    Person {
        /// The machine.
        host_id: HostId,
        /// What to do.
        op: crate::passkey::PersonOp,
    },
    /// Open a web page in the browser.
    OpenUrl(String),
    /// Sign this terminal in to the machine as a person, as `herder login` does: answered
    /// with [`Msg::LoginCode`] once there is a code to approve, then [`Msg::SignedIn`].
    LogIn(herder_client_core::FleetMachine),
    /// Show a machine by another name on this device; a failure comes back as a notice.
    RenameMachine {
        /// The machine.
        host_id: HostId,
        /// Its new name.
        name: String,
    },
    /// Unpair a machine on this device; a failure comes back as a notice.
    ForgetMachine(HostId),
    /// Pin one of a machine's addresses, disable it or put it back in the race, on this
    /// device; a failure comes back as a notice.
    SetRoute {
        /// The machine.
        host_id: HostId,
        /// One of its addresses.
        address: String,
        /// What to do with it.
        choice: herder_client_core::RouteChoice,
    },
    /// Try a machine's addresses in this order, on this device; a failure comes back as a
    /// notice.
    SetAddresses {
        /// The machine.
        host_id: HostId,
        /// Its addresses, first tried first.
        addresses: Vec<String>,
    },
    /// Sign in with a browser to the login proxy in front of one of a machine's tunnel
    /// addresses: its login page is opened, or shown, and how it went comes back as notices.
    FrontDoorSignIn {
        /// The machine.
        host_id: HostId,
        /// The tunnel address.
        address: String,
    },
    /// List this device's WireGuard configs; they come back as [`Msg::WireGuardTunnels`].
    WireGuardTunnels,
    /// Import the WireGuard config at `path` (`~` is the home directory), named after the
    /// file; a failure comes back as a notice, the configs as [`Msg::WireGuardTunnels`].
    ImportWireGuard {
        /// The config file.
        path: String,
    },
    /// Remove an imported WireGuard config, by its id; as [`Effect::ImportWireGuard`].
    RemoveWireGuard(String),
    /// Clear the screen and draw every cell anew, as after a resize.
    Repaint,
    /// Suspend the TUI and attach the local terminal to a daemon terminal.
    AttachTerminal {
        /// The machine.
        host_id: HostId,
        /// What to attach to.
        target: terminal::Target,
    },
    /// Turn the terminal's mouse reporting on or off.
    Mouse(bool),
    /// Save the app's [`crate::settings::Settings`] in the client profile.
    Save,
    /// Put text on the clipboard, through the terminal (OSC 52).
    Copy(String),
    /// Load an image for the prompt; it comes back as [`Msg::Attached`] with `word`.
    Attach {
        /// Where it comes from.
        source: crate::attach::Source,
        /// The `@path` word of the prompt that named it.
        word: Option<String>,
    },
    /// List a folder for the `@` popup; it comes back as [`Msg::Listed`].
    List(String),
    /// Show a transcript's image with the desktop's viewer (`open`), or save it to a file.
    Image {
        /// Its file name.
        name: String,
        /// Its bytes.
        data: Vec<u8>,
        /// Open it, rather than only save it.
        open: bool,
    },
}

/// Which pane keys go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The machines and sessions list.
    Sessions,
    /// The open session's transcript.
    Transcript,
    /// The open session's composer.
    Composer,
    /// The open session's pull request strip.
    Prs,
    /// Every session's pull requests, in the main pane.
    AllPrs,
    /// Everything waiting on the user, in the main pane.
    Inbox,
    /// Every session's work state, in the main pane.
    Board,
    /// The open session's task children, in its tasks tab.
    Tasks,
}

/// A row of the session list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// A machine's heading.
    Machine(HostId),
    /// Under a hub's heading, a host whose sessions the hub lists.
    Host {
        /// The hub.
        hub: HostId,
        /// The host.
        host: HostId,
    },
    /// A project's heading; `None` heads the sessions whose project is not known yet.
    Project(Option<ProjectId>),
    /// The heading of the chats, the sessions about no project, of every machine.
    Chats,
    /// The person's personal agent, pinned at the top while none runs: it says why.
    Agent,
    /// A session, `depth` levels into its task tree (0 for a top-level session).
    Session {
        /// The session.
        key: SessionKey,
        /// Nesting under its parent.
        depth: usize,
    },
}

impl Row {
    pub(crate) fn session(&self) -> Option<&SessionKey> {
        match self {
            Row::Machine(_) | Row::Host { .. } | Row::Project(_) | Row::Chats | Row::Agent => None,
            Row::Session { key, .. } => Some(key),
        }
    }

    fn same(&self, other: &Row) -> bool {
        match (self, other) {
            (Row::Machine(a), Row::Machine(b)) => a == b,
            (Row::Host { hub: a, host: x }, Row::Host { hub: b, host: y }) => a == b && x == y,
            (Row::Project(a), Row::Project(b)) => a == b,
            (Row::Chats, Row::Chats) | (Row::Agent, Row::Agent) => true,
            (Row::Session { key: a, .. }, Row::Session { key: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// Where the transcript is scrolled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scroll {
    /// First line shown; `None` follows the end as lines arrive.
    pub top: Option<usize>,
    /// Lines in the transcript at the last draw.
    pub total: usize,
    /// Lines that fit in the pane at the last draw.
    pub height: usize,
}

impl Scroll {
    /// The first line to show now.
    pub fn first_line(&self) -> usize {
        let last_page = self.total.saturating_sub(self.height);
        self.top.map_or(last_page, |top| top.min(last_page))
    }

    pub(crate) fn by(&mut self, lines: isize) {
        let last_page = self.total.saturating_sub(self.height);
        let top = self.first_line().saturating_add_signed(lines);
        // Scrolling to the end follows it again.
        self.top = (top < last_page).then_some(top);
    }

    fn page(&self) -> isize {
        isize::try_from(self.height.max(2) - 1).unwrap_or(isize::MAX)
    }
}

/// Everything the TUI shows.
#[derive(Debug)]
pub struct App {
    /// Paired machines, in pairing order.
    pub machines: Vec<Machine>,
    /// Every listed session of every machine.
    pub sessions: HashMap<SessionKey, Session>,
    /// The row the user selected; until they move, [`App::selected`] is the first session.
    pub(crate) chosen: Option<Row>,
    /// The session the main pane shows.
    pub open: Option<SessionKey>,
    /// Which pane keys go to.
    pub focus: Focus,
    /// Whether the key help is shown.
    pub help: bool,
    /// The first help row shown, when the help does not fit.
    pub help_scroll: usize,
    /// Where the open transcript is scrolled.
    pub scroll: Scroll,
    /// The composer, palette and new-session dialog.
    pub compose: Compose,
    /// The pull request strip, view and link prompt.
    pub prs: Prs,
    /// A message for the status line, until the next key.
    pub notice: Option<String>,
    /// The machines panel, if shown.
    pub machine_panel: Option<MachinePanel>,
    /// The terminal picker, while it is open.
    pub terminals: Option<Picker>,
    /// Primary sessions whose children the session list hides.
    pub folded: HashSet<SessionKey>,
    /// The inbox's selection and answer editor.
    pub inbox: Inbox,
    /// The board's selection.
    pub board: Board,
    /// The accounts screen, if shown.
    pub account_screen: Option<AccountScreen>,
    /// The switch dialog, while it is open.
    pub switch: Option<Switch>,
    /// The fork dialog, while it is open.
    pub fork: Option<Fork>,
    /// The dialog supplying a secret an agent asked for, while it is open.
    pub supply: Option<crate::supply::Supply>,
    /// How the session list groups sessions.
    pub grouping: Grouping,
    /// Whether the session list shows archived sessions, which it hides by default.
    pub show_archived: bool,
    /// Whether taps and the wheel drive the TUI; `:mouse off` hands them to the terminal.
    pub mouse: bool,
    /// The glyph set `:glyphs` chose; `None` picks by the screen's width.
    pub glyphs: Option<Glyphs>,
    /// The colours the screen draws with; `ansi`, today's look, until the settings choose.
    pub theme: Theme,
    /// Columns the screen is drawn in, last column aside: set as each frame starts.
    pub width: u16,
    /// Where the last frame's tappable and scrollable spots are.
    pub hits: Hits,
    /// What the press of a tap in progress landed on.
    pub(crate) pressed: Option<Click>,
    /// Where the press of a drag in progress landed, and the row it last reached.
    pub(crate) dragged: Option<(u16, u16, u16)>,
    /// The transcript text the mouse selected, until the next press or key.
    pub(crate) selection: Option<crate::selection::Selection>,
    /// The clicks so far of a double- or triple-click on the transcript.
    pub(crate) clicks: Option<crate::selection::Clicks>,
    /// What the last frame's action bar buttons do, in order; empty on a wide screen.
    pub(crate) bar: Vec<Click>,
    /// The action bar button Tab moved to, which Enter presses.
    pub bar_focus: Option<usize>,
    /// When `ctrl+x` was pressed, while it waits for its key.
    pub leader: Option<std::time::Instant>,
    /// Sessions whose turn ended since the user last opened them: *done*, on this client.
    pub done: HashSet<SessionKey>,
    /// The sidebar's width and fold, and the details panel's toggle.
    pub layout: Layout,
    /// The selected row of the open session's tasks tab.
    pub task_cursor: usize,
    /// The first drawn line of the sidebar's project tree.
    pub tree_offset: usize,
    /// A drag on the sidebar's edge is resizing it.
    pub(crate) resizing: bool,
    /// The open transcript's item cursor and folds.
    pub chat: Chat,
    /// The person's personal agent on their hub.
    pub agent: crate::personal_agent::Agent,
    /// The time the screen shows; `None` is the clock's. Tests fix it.
    pub clock: Option<Timestamp>,
    /// Counts the inputs that may change what a transcript shows: all but those that only
    /// scroll, move the item cursor or edit the prompt.
    pub(crate) revision: u64,
    /// The open transcript's rows, as built at a [`App::revision`].
    pub(crate) transcript: crate::views::TranscriptCache,
    /// The latest events asked for of sessions opened before their journal had replayed that
    /// far; see [`App::ask_latest`].
    pub(crate) latest: HashMap<SessionKey, Latest>,
}

/// Where the latest events asked for of a session stand.
#[derive(Debug)]
pub(crate) enum Latest {
    /// Asked for, or shown until the replay reached them: they are not asked for again.
    Asked,
    /// Folded on their own, the transcript shows them until the replay reaches them.
    Shown(Box<Session>),
}

impl Default for App {
    fn default() -> Self {
        Self {
            machines: Vec::new(),
            sessions: HashMap::new(),
            chosen: None,
            open: None,
            focus: Focus::Sessions,
            help: false,
            help_scroll: 0,
            scroll: Scroll::default(),
            compose: Compose::default(),
            prs: Prs::default(),
            notice: None,
            machine_panel: None,
            terminals: None,
            folded: HashSet::new(),
            inbox: Inbox::default(),
            board: Board::default(),
            account_screen: None,
            switch: None,
            fork: None,
            supply: None,
            grouping: Grouping::default(),
            show_archived: false,
            mouse: true,
            glyphs: None,
            theme: Theme::ansi(),
            width: 0,
            hits: Hits::default(),
            pressed: None,
            dragged: None,
            selection: None,
            clicks: None,
            bar: Vec::new(),
            bar_focus: None,
            leader: None,
            done: HashSet::new(),
            layout: Layout::default(),
            task_cursor: 0,
            tree_offset: 0,
            resizing: false,
            chat: Chat::default(),
            agent: Default::default(),
            clock: None,
            revision: 0,
            transcript: crate::views::TranscriptCache::default(),
            latest: HashMap::new(),
        }
    }
}

impl App {
    /// The theme and the glyph set the screen draws with.
    pub fn ui(&self) -> Ui<'_> {
        Ui::new(&self.theme, Glyphs::for_width(self.glyphs, self.width))
    }

    /// The time now, as the screen shows it.
    pub fn now(&self) -> Timestamp {
        self.clock.unwrap_or_else(Timestamp::now)
    }

    /// Whether the screen moves on its own: the open session's turn runs, and its spinner
    /// with it.
    pub fn animating(&self) -> bool {
        self.open_session()
            .is_some_and(|session| session.turn.is_some())
            && matches!(
                self.focus,
                Focus::Transcript | Focus::Composer | Focus::Prs | Focus::Sessions
            )
    }

    /// Folds in one input; returns what the event loop must do.
    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        if !self.keeps_transcript(&msg) {
            self.revision += 1;
        }
        let mut effects = self.handle(msg);
        effects.extend(self.ask_latest());
        effects
    }

    /// Asks once for the latest events of the open session while its journal is still on its
    /// way. A session this terminal holds little of replays from its start, which takes
    /// minutes for a long one on a slow link, and its latest messages come last: the
    /// transcript shows them meanwhile.
    fn ask_latest(&mut self) -> Option<Effect> {
        let key = self.open.as_ref()?;
        if self.latest.contains_key(key) {
            return None;
        }
        let held = self.sessions.get(key)?.seq;
        let head = self
            .machines
            .iter()
            .find(|machine| machine.host_id == key.host_id)?
            .sessions
            .iter()
            .find(|head| head.session_id == key.session_id)?
            .head_seq;
        if held >= head {
            return None;
        }
        self.latest.insert(key.clone(), Latest::Asked);
        Some(Effect::Send {
            host_id: key.host_id.clone(),
            command: CommandBody::GetLatestEvents {
                session_id: key.session_id.clone(),
            },
            origin: Origin::Latest(key.clone()),
        })
    }

    /// The session whose transcript shows for `key`: its latest events while the replay has
    /// yet to reach them, else the session; and whether it is the latest events.
    pub(crate) fn shown(&self, key: &SessionKey) -> Option<(&Session, bool)> {
        match self.latest.get(key) {
            Some(Latest::Shown(latest)) => Some((latest, true)),
            _ => self.sessions.get(key).map(|session| (session, false)),
        }
    }

    fn handle(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Key(key) => {
                self.notice = None;
                self.selection = None;
                if key.kind != KeyEventKind::Release && self.leader.take().is_some() {
                    return match action::for_leader(key) {
                        Some(action) => self.act(action),
                        None => Vec::new(),
                    };
                }
                if let Some(effects) = self.bar_key(key) {
                    return effects;
                }
                match action::for_key(key, self) {
                    Some(action) => self.act(action),
                    None => Vec::new(),
                }
            }
            Msg::Mouse(event) => self.on_mouse(event),
            Msg::TerminalEnded(ended) => {
                self.notice = Some(ended.notice());
                Vec::new()
            }
            Msg::Resize | Msg::Focus => vec![Effect::Repaint],
            Msg::Machines(machines) => {
                let asked = newly_asked(&self.machines, &machines);
                self.machines(machines);
                self.follow_placement();
                self.open_pending();
                if asked.is_some() {
                    self.notice = asked;
                }
                self.ask_agent()
            }
            Msg::PersonDone(Ok((said, link))) => {
                self.notice = Some(said);
                link.map(Effect::Copy).into_iter().collect()
            }
            Msg::PersonDone(Err(error)) => {
                self.notice = Some(error);
                Vec::new()
            }
            Msg::Session { key, update } => {
                if let Some(session) = self.sessions.get_mut(&key) {
                    let (before, was_loaded) = (session.status, session.loaded);
                    session.apply(update);
                    // The replay reached the latest events shown meanwhile.
                    if let Some(Latest::Shown(latest)) = self.latest.get(&key)
                        && session.seq >= latest.seq
                    {
                        self.latest.insert(key.clone(), Latest::Asked);
                    }
                    self.observe(&key, before, was_loaded);
                }
                Vec::new()
            }
            Msg::Tick(now) => {
                self.tick(now);
                Vec::new()
            }
            Msg::Paste(text) => {
                if let Some(dialog) = &mut self.supply {
                    dialog.paste(&text);
                } else if !self.paste_accounts(&text)
                    && !self.paste_link(&text)
                    && !self.paste_field(&text)
                    && !self.paste_inbox(&text)
                {
                    return self.paste(&text);
                }
                Vec::new()
            }
            Msg::Attached { word, result } => self.attached(word, result),
            Msg::Listed { dir, entries } => {
                self.compose.listing = Some((dir, entries));
                Vec::new()
            }
            Msg::Sent { origin, result } => {
                // A PR command's failure for a session not in view goes to the status line.
                if let (Origin::Session(key), Err(error)) = (&origin, &result)
                    && (self.open.as_ref() != Some(key)
                        || matches!(self.focus, Focus::AllPrs | Focus::Inbox | Focus::Board))
                {
                    self.notice = Some(error.clone());
                }
                self.sent(origin, result)
            }
            Msg::Notice(text) => {
                self.notice = Some(text);
                Vec::new()
            }
            Msg::WireGuardTunnels(tunnels, gateway) => {
                self.remote_access_tunnels(tunnels, gateway);
                Vec::new()
            }
            Msg::LoginCode(code) => {
                self.login_code(code);
                Vec::new()
            }
            Msg::SignedIn(result) => {
                self.signed_in(result);
                Vec::new()
            }
        }
    }

    /// Inserts the first line of pasted text into the link prompt, or the switch picker's
    /// search or model; whether one was open.
    fn paste_field(&mut self, text: &str) -> bool {
        // Terminals paste a line break as a lone `\r`, which `str::lines` keeps.
        let line = text.trim().split(['\r', '\n']).next().unwrap_or("").trim();
        if let Some(prompt) = &mut self.prs.prompt {
            prompt.text.push_str(line);
        } else if let Some(switch) = &mut self.switch {
            if line.is_empty() {
                return true;
            }
            switch.error = None;
            if switch.editing {
                switch.model.push_str(line);
            } else {
                switch.selected = 0;
                switch.search.push_str(line);
            }
        } else {
            return false;
        }
        true
    }

    /// Whether `msg` leaves every transcript as it is: time passing, the wheel, and keys
    /// that only scroll, move the item cursor or edit the prompt. Anything else may change
    /// a session, the machines or how items show, so the open transcript is built again.
    fn keeps_transcript(&self, msg: &Msg) -> bool {
        use ratatui::crossterm::event::MouseEventKind;
        match msg {
            Msg::Tick(_) => true,
            Msg::Mouse(event) => matches!(
                event.kind,
                MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
                    | MouseEventKind::Moved
                    | MouseEventKind::Down(_)
                    | MouseEventKind::Drag(_)
            ),
            Msg::Key(key) if self.leader.is_none() && self.bar_focus.is_none() => matches!(
                action::for_key(*key, self),
                Some(
                    Action::Up
                        | Action::Down
                        | Action::PageUp
                        | Action::PageDown
                        | Action::Top
                        | Action::Bottom
                        | Action::Chat(ChatAct::Prev | ChatAct::Next)
                        | Action::Compose(
                            Act::Key(_)
                                | Act::Newline
                                | Act::Write
                                | Act::Completion(_)
                                | Act::HidePopup
                                | Act::Recall(_)
                                | Act::Button(_)
                                | Act::Highlight(_)
                        )
                ) | None
            ),
            _ => false,
        }
    }

    /// Carries out one user action.
    pub fn act(&mut self, action: Action) -> Vec<Effect> {
        if let Action::Compose(act) = action {
            return self.compose(act);
        }
        self.compose.quit_armed = false;
        if self.help {
            match action {
                Action::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                Action::Down => self.help_scroll += 1,
                Action::PageUp => self.help_scroll = self.help_scroll.saturating_sub(10),
                Action::PageDown => self.help_scroll += 10,
                Action::Top => self.help_scroll = 0,
                // The help clamps its scroll to its last page as it draws.
                Action::Bottom => self.help_scroll = usize::MAX,
                _ => {
                    self.help = false;
                    self.help_scroll = 0;
                }
            }
            return Vec::new();
        }
        if self.terminals.is_some() {
            return self.act_in_picker(action);
        }
        match action {
            Action::Compose(_) => {}
            Action::Chat(act) => return self.chat_act(act),
            Action::Terminals => self.open_picker(),
            Action::Quit => return vec![Effect::Quit],
            Action::Reconnect => return vec![Effect::Wake],
            Action::Machines(input) => return self.machine_input(input),
            Action::Backup(input) => return self.backup_input(input),
            Action::Secrets(input) => return self.secrets_input(input),
            Action::HubUsage(input) => return self.hub_usage_input(input),
            Action::RemoteAccess(input) => return self.remote_access_input(input),
            Action::WebArtifacts(input) => return self.web_artifacts_input(input),
            Action::OpenMachines => return self.open_machines(false),
            Action::AddMachine => return self.open_machines(true),
            Action::ToggleHelp => self.help = !self.help,
            Action::Pr(action) => return self.act_pr(action),
            Action::Inbox(action) => return self.act_inbox(action),
            Action::Board(action) => return self.act_board(action),
            Action::Fold => self.fold(),
            Action::OpenAccounts => {
                self.account_screen
                    .get_or_insert_with(AccountScreen::default);
            }
            Action::Accounts(input) => return self.account_input(input),
            Action::OpenSwitch => self.open_switch(),
            Action::Switch(input) => return self.switch_input(input),
            Action::Group => self.toggle_grouping(),
            Action::ToggleArchived => self.show_archived = !self.show_archived,
            Action::OpenFork => self.open_fork(),
            Action::Fork(input) => return self.fork_input(input),
            Action::Supply(input) => return self.supply_input(input),
            Action::Rename => self.open_rename(),
            Action::Retitle => return self.retitle(),
            Action::Leader => self.arm_leader(std::time::Instant::now()),
            Action::GoTo => self.focus = Focus::Sessions,
            Action::Resume => {
                if self.open.is_some() {
                    self.focus = Focus::Transcript;
                }
            }
            Action::Parent => self.select_parent(),
            Action::ToggleSidebar => {
                self.toggle_sidebar();
                return vec![Effect::Save];
            }
            Action::ToggleDetails => self.layout.details = !self.layout.details,
            Action::Attention(at) => self.open_attention(at),
            Action::Tab(tab) => self.show_tab(tab),
            Action::Open if self.focus == Focus::Tasks => {
                if let Some(key) = self.tasks().into_iter().nth(self.task_cursor) {
                    self.open_key(key);
                }
            }
            Action::Palette(input) => return self.palette_input(input),
            Action::NewSession(input) => return self.new_session_input(input),
            Action::Open => {
                let selected = self.selected();
                if let Some(key) = selected.as_ref().and_then(Row::session).cloned() {
                    if self.open.as_ref() != Some(&key) {
                        self.scroll = Scroll::default();
                        self.prs.strip = 0;
                        self.chat.reset();
                    }
                    // Pin the row, so new sessions listed above it do not move the selection.
                    self.chosen = selected;
                    self.done.remove(&key);
                    self.open = Some(key);
                    // Into the prompt, as OpenCode does; to the request, if one waits.
                    self.focus = Focus::Transcript;
                    if !self.asking() {
                        self.compose(Act::Write);
                    }
                }
            }
            Action::SwitchPane => {
                self.focus = match self.focus {
                    Focus::Sessions if self.open.is_some() => Focus::Transcript,
                    _ => Focus::Sessions,
                };
            }
            Action::Back if self.focus == Focus::Tasks => self.focus = Focus::Transcript,
            Action::Back => self.focus = Focus::Sessions,
            Action::Up | Action::Down | Action::PageUp | Action::PageDown => {
                let (step, page) = match action {
                    Action::Up => (-1, false),
                    Action::Down => (1, false),
                    Action::PageUp => (-1, true),
                    _ => (1, true),
                };
                match self.focus {
                    Focus::Sessions => self.select_by(if page { step * 10 } else { step }),
                    Focus::Tasks => {
                        let last = self.tasks().len().saturating_sub(1);
                        self.task_cursor = self.task_cursor.saturating_add_signed(step).min(last);
                    }
                    Focus::Transcript | Focus::Composer => {
                        let lines = if page {
                            step * self.scroll.page()
                        } else {
                            step
                        };
                        self.scroll.by(lines);
                    }
                    // Their keys are taken by `prs::for_key`, `inbox::for_key` and `board::for_key` first.
                    Focus::Prs | Focus::AllPrs | Focus::Inbox | Focus::Board => {}
                }
            }
            Action::Top => match self.focus {
                Focus::Sessions => self.chosen = self.rows().into_iter().next(),
                Focus::Tasks => self.task_cursor = 0,
                Focus::Transcript | Focus::Composer => self.scroll.top = Some(0),
                Focus::Prs | Focus::AllPrs | Focus::Inbox | Focus::Board => {}
            },
            Action::Bottom => match self.focus {
                Focus::Sessions => self.chosen = self.rows().pop(),
                Focus::Tasks => self.task_cursor = self.tasks().len().saturating_sub(1),
                Focus::Transcript | Focus::Composer => self.scroll.top = None,
                Focus::Prs | Focus::AllPrs | Focus::Inbox | Focus::Board => {}
            },
        }
        Vec::new()
    }

    /// Opens the terminal picker for the selected session, or says why it cannot.
    pub(crate) fn open_picker(&mut self) {
        let Some(session) = self.selected().as_ref().and_then(Row::session).cloned() else {
            return;
        };
        match terminal::refusal(&self.machines, &session.host_id) {
            Some(refusal) => self.notice = Some(refusal.to_owned()),
            None => {
                self.terminals = Some(Picker {
                    session,
                    selected: 0,
                })
            }
        }
    }

    /// Carries out an action while the terminal picker is open.
    fn act_in_picker(&mut self, action: Action) -> Vec<Effect> {
        let Some(picker) = self.terminals.as_mut() else {
            return Vec::new();
        };
        let rows = terminal::rows(self.machines.as_slice(), &picker.session);
        let last = rows.len().saturating_sub(1);
        picker.selected = picker.selected.min(last);
        match action {
            Action::Quit => return vec![Effect::Quit],
            Action::Up => picker.selected = picker.selected.saturating_sub(1),
            Action::Down => picker.selected = (picker.selected + 1).min(last),
            Action::Top => picker.selected = 0,
            Action::Bottom => picker.selected = last,
            Action::Open => {
                let host_id = picker.session.host_id.clone();
                let target = rows[picker.selected].clone();
                self.terminals = None;
                return vec![Effect::AttachTerminal { host_id, target }];
            }
            Action::Back | Action::Terminals => self.terminals = None,
            _ => {}
        }
        Vec::new()
    }

    /// The sessions to keep subscribed: every listed one, since the list shows their status
    /// and task tree, which only their events carry.
    pub fn wanted(&self) -> HashSet<SessionKey> {
        self.sessions.keys().cloned().collect()
    }

    /// The session list: each machine, then its sessions, newest first, each followed by its
    /// children, oldest first, unless it is folded. Under a hub, each host its sessions run
    /// on heads them.
    pub fn rows(&self) -> Vec<Row> {
        self.tree(true)
    }

    /// [`App::rows`] with every task unfolded.
    pub fn all_rows(&self) -> Vec<Row> {
        self.tree(false)
    }

    fn tree(&self, fold: bool) -> Vec<Row> {
        let mut rows = self.pinned();
        if self.grouping == Grouping::Projects {
            rows.extend(self.project_rows(fold));
            return rows;
        }
        let hidden = self.hidden();
        for machine in &self.machines {
            rows.push(Row::Machine(machine.host_id.clone()));
            // The daemon lists sessions oldest first.
            let keys = |host: Option<&HostId>| -> Vec<SessionKey> {
                machine
                    .sessions
                    .iter()
                    .filter(|head| host.is_none() || head.host_id.as_ref() == host)
                    .map(|head| SessionKey {
                        host_id: machine.host_id.clone(),
                        session_id: head.session_id.clone(),
                    })
                    .filter(|key| !self.shadowed(key) && !hidden.contains(key))
                    .collect()
            };
            if machine.hosts.is_empty() {
                rows.extend(self.forest(&keys(None), fold));
                continue;
            }
            // A hub: each host, then the sessions that run on it.
            for host in &machine.hosts {
                rows.push(Row::Host {
                    hub: machine.host_id.clone(),
                    host: host.host_id.clone(),
                });
                rows.extend(self.forest(&keys(Some(&host.host_id)), fold));
            }
        }
        rows
    }

    /// The sessions the session list leaves out: none while archived sessions are shown, else
    /// the archived ones that lead no live session. An archived parent with a live child stays
    /// as its root, so archiving a parent never takes its tree apart.
    /// The person's personal agent and its helpers are left out too: the agent is pinned at
    /// the top ([`App::pinned`]), and its helpers show in its transcript. So are a scheduled
    /// job's runs that wait on no one ([`App::quiet_runs`]).
    pub(crate) fn hidden(&self) -> HashSet<SessionKey> {
        let mut hidden = self.agent_sessions();
        hidden.extend(self.quiet_runs());
        if self.show_archived {
            return hidden;
        }
        // Every live session and its ancestors; `insert` stops a parent cycle.
        let mut leading = HashSet::new();
        for key in self.sessions.keys().filter(|key| !self.archived(key)) {
            let mut key = Some(key.clone());
            while let Some(current) = key.filter(|current| leading.insert(current.clone())) {
                key = self.primary(&current).map(|(parent, _)| parent);
            }
        }
        hidden.extend(
            self.sessions
                .keys()
                .filter(|key| self.archived(key) && !leading.contains(*key))
                .cloned(),
        );
        hidden
    }

    /// The rows pinned at the top of the session list: the person's agent's session, or, while
    /// none runs, why.
    fn pinned(&self) -> Vec<Row> {
        match self.agent_key() {
            Some(key) => vec![Row::Session { key, depth: 0 }],
            None if self.agent_waiting().is_some() => vec![Row::Agent],
            None => Vec::new(),
        }
    }

    /// The sessions of a scheduled job's runs none of whose task tree waits on the user: the
    /// job's run history in the apps opens them, so the list leaves them out. A child follows
    /// its tree's top.
    fn quiet_runs(&self) -> HashSet<SessionKey> {
        let top = |key: &SessionKey| {
            let mut top = key.clone();
            let mut seen = HashSet::from([top.clone()]);
            while let Some((parent, _)) = self.primary(&top)
                && seen.insert(parent.clone())
            {
                top = parent;
            }
            top
        };
        let runs: Vec<(&SessionKey, SessionKey)> = self
            .sessions
            .keys()
            .map(|key| (key, top(key)))
            .filter(|(_, top)| {
                self.head(top)
                    .is_some_and(|head| head.schedule_run.is_some())
            })
            .collect();
        let waiting: HashSet<&SessionKey> = runs
            .iter()
            .filter(|(key, _)| {
                self.sessions[*key].needs_user()
                    || self
                        .head(key)
                        .is_some_and(|head| head.status == SessionStatus::NeedsYou)
            })
            .map(|(_, top)| top)
            .collect();
        runs.iter()
            .filter(|(_, top)| !waiting.contains(top))
            .map(|(key, _)| (*key).clone())
            .collect()
    }

    /// How `key`'s machine lists its session.
    pub(crate) fn head(&self, key: &SessionKey) -> Option<&SessionHead> {
        self.machines
            .iter()
            .find(|machine| machine.host_id == key.host_id)?
            .sessions
            .iter()
            .find(|head| head.session_id == key.session_id)
    }

    /// Whether `key`'s session is archived, by its listing. Not by its events: they replay a
    /// page at a time, and until the page with the archive lands the session would count as
    /// live, so the list would grow and reshuffle while archived sessions load. The machine
    /// lists every change of status as it lands.
    pub(crate) fn archived(&self, key: &SessionKey) -> bool {
        self.head(key)
            .is_some_and(|head| head.status == SessionStatus::Archived)
    }

    /// The id of `key`'s session's parent: as its events have it, else, until they load, as
    /// its listing does, so a task's tree holds while they replay.
    fn parent_id(&self, key: &SessionKey) -> Option<&SessionId> {
        self.sessions
            .get(key)
            .and_then(|session| session.parent.as_ref())
            .or_else(|| self.head(key)?.parent.as_ref())
    }

    /// The host that runs `key`'s session: a hub lists its hosts' sessions.
    fn runs_on(&self, key: &SessionKey) -> HostId {
        self.head(key)
            .and_then(|head| head.host_id.clone())
            .unwrap_or_else(|| key.host_id.clone())
    }

    /// The copy of `key`'s session's parent to list it under: on the child's host unless the
    /// parent runs on another machine, as that host lists it or else a hub that replicates it.
    fn parent_key(&self, key: &SessionKey) -> Option<SessionKey> {
        let session_id = self.parent_id(key)?.clone();
        let host = self
            .sessions
            .get(key)
            .and_then(|session| session.parent_host.clone())
            .or_else(|| self.head(key)?.parent_host.clone())
            .unwrap_or_else(|| self.runs_on(key));
        let copy = |host_id: &HostId| SessionKey {
            host_id: host_id.clone(),
            session_id: session_id.clone(),
        };
        let hubs = self.machines.iter().filter(|machine| {
            machine.host_id != host
                && machine.sessions.iter().any(|head| {
                    head.session_id == session_id && head.host_id.as_ref() == Some(&host)
                })
        });
        let copies: Vec<SessionKey> = std::iter::once(copy(&host))
            .chain(hubs.map(|hub| copy(&hub.host_id)))
            .filter(|copy| self.sessions.contains_key(copy))
            .collect();
        copies
            .iter()
            .find(|copy| !self.shadowed(copy))
            .or(copies.first())
            .cloned()
            .or_else(|| Some(copy(&host)))
    }

    /// How many listed sessions are archived, shown or not.
    pub fn archived_count(&self) -> usize {
        self.sessions
            .keys()
            .filter(|key| !self.shadowed(key) && self.archived(key))
            .count()
    }

    /// The session rows of `keys`, given oldest first: newest first, each followed by its
    /// children among `keys`, unless it is folded: the live ones oldest first, then the
    /// archived ones.
    pub(crate) fn forest(&self, keys: &[SessionKey], fold: bool) -> Vec<Row> {
        let listed: HashSet<&SessionKey> = keys.iter().collect();
        let parent = |key: &SessionKey| {
            let parent = self.parent_key(key)?;
            (listed.contains(&parent) && parent != *key).then_some(parent)
        };
        let mut children: HashMap<SessionKey, Vec<&SessionKey>> = HashMap::new();
        let mut roots = Vec::new();
        for key in keys {
            match parent(key) {
                Some(parent) => children.entry(parent).or_default().push(key),
                None => roots.push(key),
            }
        }
        let mut rows = Vec::new();
        let mut stack: Vec<(&SessionKey, usize)> = roots.into_iter().map(|key| (key, 0)).collect();
        let mut seen = HashSet::new();
        while let Some((key, depth)) = stack.pop() {
            if !seen.insert(key) {
                continue;
            }
            rows.push(Row::Session {
                key: key.clone(),
                depth,
            });
            if fold && self.folded.contains(key) {
                continue;
            }
            if let Some(kids) = children.get_mut(key) {
                kids.sort_by_key(|kid| self.archived(kid));
                stack.extend(kids.iter().rev().map(|kid| (*kid, depth + 1)));
            }
        }
        rows
    }

    /// The listed children of `key`'s session, in no order.
    pub fn children(&self, key: &SessionKey) -> Vec<&SessionKey> {
        self.sessions
            .keys()
            .filter(|child| {
                *child != key
                    && self.parent_id(child) == Some(&key.session_id)
                    && self.parent_key(child).as_ref() == Some(key)
            })
            .collect()
    }

    /// The listed primary session of `key`'s session, for a child.
    pub fn primary(&self, key: &SessionKey) -> Option<(SessionKey, &Session)> {
        let primary = self.parent_key(key)?;
        let session = self.sessions.get(&primary)?;
        (primary != *key).then_some((primary, session))
    }

    /// Folds the selected task's children away, or unfolds them. On a child, folds its
    /// primary and selects it.
    fn fold(&mut self) {
        let Some(key) = self.selected().as_ref().and_then(Row::session).cloned() else {
            return;
        };
        if !self.children(&key).is_empty() {
            if !self.folded.remove(&key) {
                self.folded.insert(key);
            }
        } else if let Some((primary, _)) = self.primary(&key) {
            self.folded.insert(primary.clone());
            self.chosen = Some(Row::Session {
                key: primary,
                depth: 0,
            });
        }
    }

    /// Unfolds the task `key`'s session belongs to, so its row is listed.
    pub(crate) fn reveal(&mut self, key: &SessionKey) {
        if let Some((primary, _)) = self.primary(key) {
            self.folded.remove(&primary);
        }
    }

    /// The open session, if it is still listed.
    pub fn open_session(&self) -> Option<&Session> {
        self.open.as_ref().and_then(|key| self.sessions.get(key))
    }

    fn machines(&mut self, machines: Vec<Machine>) {
        let listed: HashSet<SessionKey> = machines
            .iter()
            .flat_map(|machine| {
                machine.sessions.iter().map(|head| SessionKey {
                    host_id: machine.host_id.clone(),
                    session_id: head.session_id.clone(),
                })
            })
            .collect();
        self.sessions.retain(|key, _| listed.contains(key));
        self.folded.retain(|key| listed.contains(key));
        for key in listed {
            let id = key.session_id.clone();
            self.sessions.entry(key).or_insert_with(|| Session::new(id));
        }
        self.machines = machines;
        if self
            .open
            .as_ref()
            .is_some_and(|key| !self.sessions.contains_key(key))
        {
            self.open = None;
            self.focus = Focus::Sessions;
        }
        let rows = self.rows();
        if let Some(chosen) = &self.chosen
            && !rows.iter().any(|row| row.same(chosen))
        {
            self.chosen = None;
        }
    }

    /// Selects `row` of the session list.
    pub fn choose_row(&mut self, row: Row) {
        self.chosen = Some(row);
    }

    pub(crate) fn select_by(&mut self, step: isize) {
        let rows = self.rows();
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let index = match self.selected_index(&rows) {
            Some(at) => at.saturating_add_signed(step).min(last),
            None => 0,
        };
        self.chosen = rows.into_iter().nth(index);
    }

    /// The selected row of the session list.
    pub fn selected(&self) -> Option<Row> {
        let rows = self.rows();
        self.selected_index(&rows).map(|index| rows[index].clone())
    }

    /// Index of the selected row in `rows`, which are [`App::rows`]: the chosen row, else the
    /// first session, else the first machine.
    pub fn selected_index(&self, rows: &[Row]) -> Option<usize> {
        match &self.chosen {
            Some(chosen) => rows.iter().position(|row| row.same(chosen)),
            None => rows
                .iter()
                .position(|row| row.session().is_some())
                .or((!rows.is_empty()).then_some(0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use herder_protocol::SessionStatus;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    use super::*;
    use crate::fake::{self, key, machine};

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.update(Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    /// Opens the selected session and leaves its prompt for NAVIGATE.
    fn open(app: &mut App) {
        press(app, KeyCode::Enter);
        press(app, KeyCode::Esc);
    }

    fn session(host: &str, id: &str, depth: usize) -> Row {
        Row::Session {
            key: key(host, id),
            depth,
        }
    }

    #[test]
    fn rows_put_children_under_their_parent_and_newest_sessions_first() {
        let app = fake::tree();
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s2", 0),
                session("h1", "s3", 1),
                session("h1", "s4", 1),
                session("h1", "s1", 0),
            ]
        );
    }

    #[test]
    fn a_hubs_sessions_come_under_their_host() {
        let host = |host: &str| Row::Host {
            hub: HostId::new("v"),
            host: HostId::new(host),
        };
        assert_eq!(
            fake::hub().rows(),
            [
                Row::Machine(HostId::new("v")),
                host("devbox"),
                session("v", "s3", 0),
                session("v", "s1", 0),
                host("laptop"),
                session("v", "s2", 0),
            ]
        );
    }

    #[test]
    fn a_scheduled_run_is_listed_only_while_its_tree_waits_on_the_user() {
        let mut app = fake::tree();
        let mut machines = app.machines.clone();
        machines[0].sessions[1].schedule_run = Some(herder_protocol::RunRef {
            schedule_id: herder_protocol::ScheduleId::new("nightly"),
            run_id: herder_protocol::RunId::new("run-1"),
        });
        app.update(Msg::Machines(machines));
        // s2, the run, needs the user: it stays, with its children under it.
        let all = [
            Row::Machine(HostId::new("h1")),
            session("h1", "s2", 0),
            session("h1", "s3", 1),
            session("h1", "s4", 1),
            session("h1", "s1", 0),
        ];
        assert_eq!(app.rows(), all);

        // Answered, it leaves the list, and its children with it.
        fake::feed(
            &mut app,
            "h1",
            "s2",
            fake::update("s2", 2, vec![fake::status(SessionStatus::Idle)], vec![]),
        );
        let quiet = [Row::Machine(HostId::new("h1")), session("h1", "s1", 0)];
        assert_eq!(app.rows(), quiet);
        app.grouping = crate::projects::Grouping::Projects;
        assert!(
            !app.rows()
                .iter()
                .any(|row| row.session() == Some(&key("h1", "s2"))),
            "nor is it listed by project"
        );
        app.grouping = crate::projects::Grouping::Machines;

        // A child of it needing the user brings the run back.
        fake::feed(
            &mut app,
            "h1",
            "s3",
            fake::update("s3", 2, vec![fake::status(SessionStatus::NeedsYou)], vec![]),
        );
        assert_eq!(app.rows(), all);
    }

    #[test]
    fn a_child_whose_parent_is_not_listed_is_top_level() {
        let mut app = App {
            grouping: crate::projects::Grouping::Machines,
            ..App::default()
        };
        app.update(Msg::Machines(vec![machine("h1", "box", &["s3"])]));
        fake::feed(
            &mut app,
            "h1",
            "s3",
            fake::update(
                "s3",
                1,
                vec![fake::created("b", Some("s2"), Some("t"))],
                vec![],
            ),
        );
        assert_eq!(
            app.rows(),
            [Row::Machine(HostId::new("h1")), session("h1", "s3", 0)]
        );
    }

    fn archive(app: &mut App, id: &str) {
        fake::feed(
            app,
            "h1",
            id,
            fake::update(id, 2, vec![fake::status(SessionStatus::Archived)], vec![]),
        );
    }

    #[test]
    fn archiving_a_parent_keeps_its_children_under_it() {
        let mut app = fake::tree();
        archive(&mut app, "s2");
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s2", 0),
                session("h1", "s3", 1),
                session("h1", "s4", 1),
                session("h1", "s1", 0),
            ]
        );
    }

    #[test]
    fn archiving_a_child_hides_it_until_archived_sessions_are_shown() {
        let mut app = fake::tree();
        archive(&mut app, "s3");
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s2", 0),
                session("h1", "s4", 1),
                session("h1", "s1", 0),
            ]
        );
        app.show_archived = true;
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s2", 0),
                session("h1", "s4", 1),
                session("h1", "s3", 1),
                session("h1", "s1", 0),
            ]
        );
    }

    #[test]
    fn a_task_tree_archived_whole_is_hidden_until_archived_sessions_are_shown() {
        let mut app = fake::tree();
        for id in ["s2", "s3", "s4"] {
            archive(&mut app, id);
        }
        assert_eq!(
            app.rows(),
            [Row::Machine(HostId::new("h1")), session("h1", "s1", 0)]
        );
        app.show_archived = true;
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s2", 0),
                session("h1", "s3", 1),
                session("h1", "s4", 1),
                session("h1", "s1", 0),
            ]
        );
    }

    #[test]
    fn archived_sessions_stay_put_while_their_events_replay_a_page_at_a_time() {
        let mut app = fake::sidebar();
        press(&mut app, KeyCode::Char('j'));
        let rows = app.rows();
        let selected = app.selected();
        assert_eq!(app.archived_count(), 3);
        // The first page of `s9`'s events: it ran before it was archived. Its listing still
        // says archived, so it neither joins the list nor leaves the count.
        app.update(Msg::Session {
            key: key("h2", "s9"),
            update: fake::update(
                "s9",
                1,
                vec![
                    fake::created_in("/work/app", "herder/later", None, None),
                    fake::status(SessionStatus::Running),
                ],
                vec![],
            ),
        });
        assert_eq!(app.archived_count(), 3);
        assert_eq!(app.rows(), rows);
        assert_eq!(app.selected(), selected);
    }

    #[test]
    fn a_child_is_listed_under_its_parent_before_its_events_load() {
        let mut machine = machine("h1", "box", &["s1", "s2"]);
        machine.sessions[1].parent = Some(SessionId::new("s1"));
        let mut app = App {
            grouping: Grouping::Machines,
            ..App::default()
        };
        app.update(Msg::Machines(vec![machine]));
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s1", 0),
                session("h1", "s2", 1),
            ]
        );
    }

    #[test]
    fn a_child_on_another_machine_is_listed_under_its_parent() {
        // box's s1 spawned s2 on mac, and s3 on a machine only the hub reaches.
        let mut boxed = machine("h1", "box", &["s1"]);
        let mut mac = machine("h2", "mac", &["s2"]);
        let mut hub = machine("v1", "hub", &["s3"]);
        hub.sessions[0].host_id = Some(HostId::new("h3"));
        for head in [&mut mac.sessions[0], &mut hub.sessions[0]] {
            head.parent = Some(SessionId::new("s1"));
            head.parent_host = Some(HostId::new("h1"));
        }
        for head in [
            &mut boxed.sessions[0],
            &mut mac.sessions[0],
            &mut hub.sessions[0],
        ] {
            head.project_id = Some(ProjectId::new("p"));
        }
        let mut app = App::default();
        app.update(Msg::Machines(vec![boxed, mac, hub]));
        assert_eq!(
            app.rows(),
            [
                Row::Project(Some(ProjectId::new("p"))),
                session("h1", "s1", 0),
                session("h2", "s2", 1),
                session("v1", "s3", 1),
            ]
        );
        assert_eq!(
            app.primary(&key("h2", "s2")).map(|(key, _)| key),
            Some(key("h1", "s1"))
        );
    }

    #[test]
    fn every_listed_session_is_wanted_and_unlisted_ones_are_dropped() {
        let mut app = fake::tree();
        assert_eq!(app.wanted().len(), 4);
        open(&mut app);
        assert_eq!(app.open, Some(key("h1", "s2")));

        app.update(Msg::Machines(vec![machine("h1", "box", &["s1"])]));
        assert_eq!(app.wanted(), HashSet::from([key("h1", "s1")]));
        assert_eq!(app.open, None);
        assert_eq!(app.focus, Focus::Sessions);
        assert_eq!(app.selected(), Some(session("h1", "s1", 0)));
        // Updates for a dropped session change nothing.
        fake::feed(&mut app, "h1", "s2", fake::update("s2", 9, vec![], vec![]));
        assert!(!app.sessions.contains_key(&key("h1", "s2")));
    }

    #[test]
    fn keys_move_the_selection_and_open_a_session() {
        let mut app = fake::tree();
        // The first session is selected to start with.
        assert_eq!(app.selected(), Some(session("h1", "s2", 0)));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.selected(), Some(session("h1", "s4", 1)));
        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected(), Some(session("h1", "s1", 0)));
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.selected(), Some(Row::Machine(HostId::new("h1"))));
        // A machine row opens nothing.
        open(&mut app);
        assert_eq!(app.open, None);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('j'));
        open(&mut app);
        assert_eq!(app.open, Some(key("h1", "s2")));
        assert_eq!(app.focus, Focus::Transcript);

        // In the transcript, j/k scroll instead of moving the selection.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected(), Some(session("h1", "s2", 0)));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Sessions);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Transcript);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.focus, Focus::Sessions);
    }

    #[test]
    fn an_opened_session_stays_selected_when_a_newer_one_is_listed() {
        let mut app = fake::tree();
        open(&mut app);
        let listed = machine("h1", "box", &["s1", "s2", "s3", "s4", "s5"]);
        app.update(Msg::Machines(vec![listed]));
        assert_eq!(app.rows()[1], session("h1", "s5", 0));
        assert_eq!(app.selected(), Some(session("h1", "s2", 0)));
    }

    #[test]
    fn the_selection_survives_a_new_machine_list() {
        let mut app = fake::tree();
        press(&mut app, KeyCode::Char('G'));
        let mut machines = app.machines.clone();
        machines.push(machine("h2", "other", &["x1"]));
        app.update(Msg::Machines(machines));
        assert_eq!(app.selected(), Some(session("h1", "s1", 0)));
    }

    #[test]
    fn quit_reconnect_and_help() {
        let mut app = fake::tree();
        assert_eq!(press(&mut app, KeyCode::Char('r')), [Effect::Wake]);
        press(&mut app, KeyCode::Char('?'));
        assert!(app.help);
        // While the help is shown, any key just closes it.
        assert_eq!(press(&mut app, KeyCode::Char('q')), []);
        assert!(!app.help);
        assert_eq!(press(&mut app, KeyCode::Char('q')), [Effect::Quit]);
        // With no turn to interrupt, Ctrl-C quits on its second press.
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.update(Msg::Key(ctrl_c)), []);
        assert_eq!(app.update(Msg::Key(ctrl_c)), [Effect::Quit]);
    }

    #[test]
    fn the_transcript_follows_its_end_until_scrolled_up() {
        let mut app = fake::tree();
        open(&mut app);
        app.scroll.total = 100;
        app.scroll.height = 10;
        assert_eq!(app.scroll.first_line(), 90);
        // More lines arrive while following: the end stays in view.
        app.scroll.total = 120;
        assert_eq!(app.scroll.first_line(), 110);

        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.scroll.top, Some(109));
        app.scroll.total = 130;
        assert_eq!(app.scroll.first_line(), 109, "scrolled up stays put");
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.scroll.first_line(), 100);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.scroll.first_line(), 0);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.scroll.first_line(), 0);

        // Scrolling back to the end follows again.
        for _ in 0..20 {
            press(&mut app, KeyCode::PageDown);
        }
        assert_eq!(app.scroll.top, None);
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.scroll.top, None);
    }

    #[test]
    fn opening_another_session_starts_at_its_end() {
        let mut app = fake::tree();
        open(&mut app);
        app.scroll = Scroll {
            top: Some(3),
            total: 50,
            height: 10,
        };
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('j'));
        open(&mut app);
        assert_eq!(app.open, Some(key("h1", "s3")));
        assert_eq!(app.scroll.top, None);
        assert_eq!(
            app.sessions[&key("h1", "s3")].status,
            SessionStatus::Running
        );
    }

    #[test]
    fn z_folds_a_tasks_children_and_unfolds_them() {
        let mut app = fake::tree();
        assert_eq!(app.selected(), Some(session("h1", "s2", 0)));
        press(&mut app, KeyCode::Char('z'));
        assert_eq!(
            app.rows(),
            [
                Row::Machine(HostId::new("h1")),
                session("h1", "s2", 0),
                session("h1", "s1", 0),
            ]
        );
        // Folded children stay subscribed, so the primary's badge stays current.
        assert_eq!(app.wanted().len(), 4);
        assert_eq!(app.all_rows().len(), 5);
        press(&mut app, KeyCode::Char('z'));
        assert_eq!(app.rows().len(), 5);

        // On a child, z folds its primary and selects it.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected(), Some(session("h1", "s3", 1)));
        press(&mut app, KeyCode::Char('z'));
        assert_eq!(app.rows().len(), 3);
        assert_eq!(app.selected(), Some(session("h1", "s2", 0)));

        // A session with no task does nothing.
        press(&mut app, KeyCode::Char('G'));
        press(&mut app, KeyCode::Char('z'));
        assert_eq!(app.folded, HashSet::from([key("h1", "s2")]));
    }

    #[test]
    fn plain_keys_go_back_from_every_view_a_session_list_opens() {
        let mut app = fake::with_prs();
        for back in [KeyCode::Backspace, KeyCode::Char('h')] {
            open(&mut app);
            assert_eq!(app.focus, Focus::Transcript);
            press(&mut app, back);
            assert_eq!(app.focus, Focus::Sessions);
        }
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.focus, Focus::Prs);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.focus, Focus::Transcript);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('P'));
        assert_eq!(app.focus, Focus::AllPrs);
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('I'));
        assert_eq!(app.focus, Focus::Inbox);
        press(&mut app, KeyCode::Backspace);
        assert_ne!(app.focus, Focus::Inbox);
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Backspace);
        assert!(app.machine_panel.is_none());
    }

    #[test]
    fn b_scrolls_the_transcript_up_a_page() {
        let mut app = fake::tree();
        open(&mut app);
        app.scroll.total = 100;
        app.scroll.height = 10;
        press(&mut app, KeyCode::Char('b'));
        assert_eq!(app.scroll.first_line(), 81);
    }

    #[test]
    fn a_resize_or_focus_asks_for_a_repaint() {
        let mut app = fake::tree();
        assert_eq!(app.update(Msg::Resize), [Effect::Repaint]);
        assert_eq!(app.update(Msg::Focus), [Effect::Repaint]);
    }

    #[test]
    fn a_child_knows_its_primary_and_a_primary_its_children() {
        let app = fake::tree();
        let mut children = app.children(&key("h1", "s2"));
        children.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        assert_eq!(children, [&key("h1", "s3"), &key("h1", "s4")]);
        assert!(app.children(&key("h1", "s1")).is_empty());
        let (primary, _) = app.primary(&key("h1", "s3")).unwrap();
        assert_eq!(primary, key("h1", "s2"));
        assert!(app.primary(&key("h1", "s2")).is_none());
    }

    #[test]
    fn a_paste_goes_into_the_switch_pickers_field() {
        let mut app = fake::tree();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.focus, Focus::Composer);
        app.update(Msg::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
        )));
        press(&mut app, KeyCode::Char('s'));
        // Pasting only an image comes as no text: the cursor stays.
        app.switch.as_mut().unwrap().selected = 1;
        app.update(Msg::Paste(String::new()));
        assert_eq!(app.switch.as_ref().unwrap().selected, 1);
        app.update(Msg::Paste(" work\rignored".into()));
        press(&mut app, KeyCode::Tab);
        app.update(Msg::Paste("claude-sonnet\n".into()));
        let switch = app.switch.as_ref().unwrap();
        assert_eq!(
            (switch.search.as_str(), switch.model.as_str()),
            ("work", "claude-sonnet")
        );
        assert!(app.compose.editor.is_empty());
    }
}
