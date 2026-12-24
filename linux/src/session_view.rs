//! The session view: the open session's transcript ([`crate::transcript`]) above what waits
//! on the user or the composer, as docs/tui-design.md §2.1 lays out the chat.
//!
//! - An approval or a question replaces the composer with a card, answered with its buttons
//!   or `y` / `n` and the digits, as the TUI's request panel.
//! - The composer sends with Enter and adds a line with Shift+Enter. Its controls show and
//!   switch the session's account, model and permission mode; another provider's account
//!   replays the transcript there, as the TUI's switch picker says.
//! - Images join the prompt pasted with Ctrl+V, dropped on the view or picked with the
//!   composer's attach button ([`crate::images`]); they wait over the editor, each removable,
//!   and show in the prompt's card in the transcript, where a click opens one full size.
//! - While a turn runs, a status line counts its time and the composer can stop it;
//!   prompts sent meanwhile wait, marked queued, until the daemon starts them.
//! - A prompt the machine refuses goes back to the composer as unsent, ahead of anything
//!   typed or attached since, or into its session's draft when another session is shown;
//!   prompts refused together go back in the order they were sent.
//! - Its pull requests are listed over the transcript ([`crate::prs`]); the header's menu
//!   links another.
//! - Archived and moved sessions, and a hub's, are read-only: no composer, and no linking
//!   or unlinking PRs.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use herder_client_core::Machine;
use herder_protocol::{
    Account, Answer, ApprovalDecision, CommandBody, CommandResult, ItemBody, ItemId,
    MAX_PROMPT_ATTACHMENT_BYTES, PermissionMode, PullRequest, QuestionId, Route, SessionId,
    SessionStatus, Timestamp,
};

use crate::checkpoints::CheckpointRail;
use crate::failures::{Asked, Situation};
use crate::find::FindBar;
use crate::images::{self, Attached, Gallery, Thumb};
use crate::inspector::Inspector;
use crate::lists::SessionKey;
use crate::queue::QueueTray;
use crate::session::{
    PendingApproval, PendingQuestion, Session, duration, first_line, mode_description, reason_text,
};
use crate::transcript::{self, Context, hbox, line_label, vbox, wrapped};

/// Sends a command to a machine; the error says why the daemon refused it.
pub type Sender = Rc<dyn Fn(herder_protocol::HostId, CommandBody) -> Reply>;
/// What [`Sender`] answers.
pub type Reply = Pin<Box<dyn Future<Output = Result<CommandResult, String>>>>;

/// Lines of a request's command shown before it scrolls.
const REQUEST_LINES: i32 = 15;
/// Most pixels the editor grows to before it scrolls.
const EDITOR_HEIGHT: i32 = 220;
/// Fewest pixels the editor takes: one line, with its margins.
const EDITOR_MIN_HEIGHT: i32 = 32;
/// Pixels from the bottom within which the transcript follows new items.
const FOLLOW: f64 = 48.0;

/// The permission modes, in the TUI's order.
const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AutoEdit,
    PermissionMode::FullAccess,
];

/// The session view and the widgets it redraws. Cheap to clone: every field is shared.
// screen: session
#[derive(Clone)]
pub struct SessionView {
    /// The skills a `$` being typed picks, over the editor.
    skills: crate::skill_picker::SkillPicker,
    page: adw::NavigationPage,
    /// Says the session's agents act for someone its machine no longer has.
    acts_for: adw::Banner,
    title: adw::WindowTitle,
    status: gtk::Label,
    /// The session's actions: `link-pr`.
    actions: gio::SimpleActionGroup,
    /// The session's PRs, over the transcript.
    prs: gtk::Box,
    toasts: adw::ToastOverlay,
    scroller: gtk::ScrolledWindow,
    /// Says the earlier messages load, over the latest ones shown meanwhile.
    earlier: gtk::Box,
    /// The durable entries, one widget each.
    transcript: gtk::Box,
    /// Streaming items and queued prompts, redrawn on every update.
    streaming: gtk::Box,
    status_line: gtk::Box,
    working: gtk::Label,
    spinner: gtk::Spinner,
    usage: gtk::Label,
    /// `composer`, `request` or `read-only`.
    bottom: gtk::Stack,
    request: gtk::Box,
    read_only: gtk::Label,
    composer: Composer,
    /// Find in the transcript, over it.
    find: FindBar,
    /// The user's messages, down the transcript's leading edge.
    checkpoints: CheckpointRail,
    /// What happened, turn by turn, and the numbers, beside the transcript.
    inspector: Inspector,
    inspector_pane: adw::OverlaySplitView,
    /// The messages queued on the machine, over the composer.
    queue: QueueTray,
    state: Rc<RefCell<State>>,
    follow: Rc<Cell<bool>>,
    /// The artifact viewer, while open.
    viewer: Rc<RefCell<Option<crate::artifacts::Viewer>>>,
    /// A sub-agent's page, while open.
    agent_page: Rc<RefCell<Option<crate::agents::AgentPage>>>,
}

/// The composer's widgets.
// screen: composer
#[derive(Clone)]
struct Composer {
    /// The composer's frame: the images, the editor, the controls.
    frame: gtk::Box,
    text: gtk::TextView,
    placeholder: gtk::Label,
    /// The images attached, over the editor.
    images: gtk::Box,
    images_row: gtk::ScrolledWindow,
    attach: gtk::Button,
    send: gtk::Button,
    stop: gtk::Button,
    account: gtk::MenuButton,
    account_label: gtk::Label,
    accounts: gtk::Box,
    model: gtk::MenuButton,
    model_label: gtk::Label,
    model_entry: gtk::Entry,
    models: gtk::ListBox,
    /// The permission modes, under the models in the model's popover: set once and left, they
    /// do not take the row's width from the model's name.
    modes: gtk::ListBox,
}

/// The machine, its connection and the user the acts-for banner asked the people for.
type PeopleKey = (herder_protocol::HostId, bool, herder_protocol::UserId);

/// The unsent composer contents of a session that is no longer displayed.
#[derive(Default)]
struct PromptDraft {
    text: String,
    cursor: i32,
    anchor: i32,
    images: Vec<Attached>,
}

/// A prompt sent from here, waiting to join the transcript, with its images.
struct Pending {
    /// Which one it is, in the order sent, as two may say the same.
    id: u64,
    text: String,
    images: Vec<Attached>,
}

/// The refused prompts put back at the front of a session's composer or draft since its last
/// send, in the order they were sent.
#[derive(Default)]
struct Returned(Vec<ReturnedPrompt>);

struct ReturnedPrompt {
    id: u64,
    text: String,
    /// How many of the composer's or draft's images are this prompt's.
    images: usize,
}

impl Returned {
    /// The text of `prompts` as the composer has it.
    fn text(prompts: &[ReturnedPrompt]) -> String {
        let texts: Vec<&str> = prompts
            .iter()
            .map(|prompt| prompt.text.as_str())
            .filter(|text| !text.is_empty())
            .collect();
        texts.join("\n\n")
    }

    /// Puts the refused prompt `id` among those put back before it, in the order sent, as
    /// refusals may come in any order: the character at which to insert the text, the text to
    /// insert, and the prompt's images spliced into `images`. Once what was put back has been
    /// edited, it goes to the front.
    fn add(
        &mut self,
        id: u64,
        text: &str,
        refused: Vec<Attached>,
        typed: &str,
        images: &mut Vec<Attached>,
    ) -> (usize, String) {
        let back = Self::text(&self.0);
        let kept = typed
            .strip_prefix(back.as_str())
            .is_some_and(|rest| back.is_empty() || rest.is_empty() || rest.starts_with("\n\n"));
        if !kept {
            self.0.clear();
        }
        let nth = self.0.partition_point(|prompt| prompt.id < id);
        let earlier = &self.0[..nth];
        let at = earlier
            .iter()
            .map(|prompt| prompt.images)
            .sum::<usize>()
            .min(images.len());
        let before = Self::text(earlier);
        self.0.insert(
            nth,
            ReturnedPrompt {
                id,
                text: text.to_owned(),
                images: refused.len(),
            },
        );
        images.splice(at..at, refused);
        let added = if text.is_empty() {
            String::new()
        } else if !before.is_empty() {
            format!("\n\n{text}")
        } else if typed.is_empty() {
            text.to_owned()
        } else {
            format!("{text}\n\n")
        };
        (before.chars().count(), added)
    }

    /// Counts out the image `at`, which the user removed from the composer.
    fn image_removed(&mut self, mut at: usize) {
        for prompt in &mut self.0 {
            if at < prompt.images {
                prompt.images -= 1;
                return;
            }
            at -= prompt.images;
        }
    }
}

/// What the view shows, as of the last update.
struct State {
    key: Option<SessionKey>,
    session: Session,
    machine_name: String,
    /// The machines this device is paired with, to find the hub a secret goes to.
    paired: Vec<crate::secrets::Paired>,
    accounts: Vec<Account>,
    /// Why the session cannot be driven from here, if it cannot.
    read_only: Option<&'static str>,
    status: SessionStatus,
    /// Models the app's sessions of the same provider use, for the model picker.
    recent: Vec<String>,
    /// What each entry was drawn from, by entry, with its widget.
    drawn: Vec<(String, Option<gtk::Widget>)>,
    expanded: Rc<RefCell<HashSet<ItemId>>>,
    full: Rc<RefCell<HashSet<ItemId>>>,
    /// What the PR list was drawn from: the PRs, narrow, read-only.
    drawn_prs: Option<(Vec<PullRequest>, bool, bool)>,
    /// Prompts sent from here not in the transcript yet, with their images.
    pending: Vec<Rc<Pending>>,
    /// How many prompts were sent from here, the next one's id.
    sent: u64,
    /// The images the next prompt carries, in the order they were attached.
    attached: Vec<Attached>,
    /// Images on their way into `attached`, still loading.
    loading: usize,
    /// Send was pressed while images were loading: the prompt goes once they are in.
    sends_when_loaded: bool,
    drafts: HashMap<SessionKey, PromptDraft>,
    /// The refused prompts at the front of each session's composer or draft.
    returned: HashMap<SessionKey, Returned>,
    /// The session's images, fetched for its prompts' thumbnails.
    gallery: Gallery,
    /// The bytes of the session's artifacts.
    artifacts: crate::artifacts::Store,
    /// The pages of its React and Markdown artifacts, as their machine renders them.
    previews: crate::artifacts::Store,
    /// The request the card shows, so a redraw keeps what the user typed.
    request: Option<String>,
    /// Answers to a batch of questions held here, in the order given, until the last of the
    /// batch is answered and they all go together: until then Back takes one back to change.
    /// The agent gets none before the last anyway.
    held: Vec<(QuestionId, Answer)>,
    /// The answer Back took back, shown on its question again until it is answered.
    taken_back: Option<(QuestionId, Answer)>,
    /// The request card's age label, and when the request was put.
    ages: Vec<(gtk::Label, Timestamp)>,
    compact: bool,
    sender: Option<Sender>,
    opener: Option<Rc<dyn Fn(SessionKey)>>,
    /// Whether `session` is only the latest events, the earlier ones on their way.
    latest: bool,
    /// Its machine's sessions, for its children's states.
    heads: Vec<herder_protocol::SessionHead>,
    /// Where it stands, for a failure's card.
    situation: Situation,
    /// The user the session's agents act for, its primary's for a child.
    acts_for: Option<herder_protocol::UserId>,
    /// The people of the machine, by id, as it listed them for `acts_for`'s machine,
    /// connection and user; asked again when one of them changes.
    people: Option<(PeopleKey, Option<Vec<String>>)>,
    /// The skills its agent may use, for `$` mentions.
    skills: Vec<herder_protocol::SessionSkill>,
}

impl State {
    /// The answers held for questions still pending, in the order given.
    fn held_now(&self) -> Vec<(QuestionId, Answer)> {
        self.held
            .iter()
            .filter(|(id, _)| self.session.questions.iter().any(|q| q.id == *id))
            .cloned()
            .collect()
    }

    /// The questions whose answers are held, in the order given.
    fn held_ids(&self) -> Vec<QuestionId> {
        self.held_now().into_iter().map(|(id, _)| id).collect()
    }
}

impl SessionView {
    pub fn new() -> Self {
        let title = adw::WindowTitle::new("", "");
        let status = gtk::Label::new(None);
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        let menu = gio::Menu::new();
        menu.append(Some("Find in transcript"), Some("session.find"));
        menu.append(Some("Link pull request…"), Some("session.link-pr"));
        header.pack_end(
            &gtk::MenuButton::builder()
                .icon_name("view-more-symbolic")
                .menu_model(&menu)
                .tooltip_text("Session")
                .build(),
        );
        header.pack_end(&status);
        let actions = gio::SimpleActionGroup::new();
        let prs = vbox(0);
        prs.add_css_class("pr-strip");
        prs.set_visible(false);

        let earlier = hbox(8);
        earlier.set_halign(gtk::Align::Center);
        earlier.set_margin_top(12);
        let loading = gtk::Spinner::new();
        loading.start();
        earlier.append(&loading);
        let earlier_label = gtk::Label::new(Some("Loading earlier messages"));
        earlier_label.add_css_class("meta");
        earlier.append(&earlier_label);
        earlier.set_visible(false);
        let transcript = vbox(0);
        transcript.add_css_class("transcript");
        let streaming = vbox(0);
        streaming.add_css_class("transcript");
        streaming.set_margin_top(-18);
        let column = vbox(0);
        column.append(&earlier);
        column.append(&transcript);
        column.append(&streaming);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(
                &adw::Clamp::builder()
                    .maximum_size(860)
                    .tightening_threshold(600)
                    .child(&column)
                    .build(),
            )
            .build();

        let spinner = gtk::Spinner::new();
        let working = gtk::Label::new(None);
        let usage = gtk::Label::builder()
            .hexpand(true)
            .xalign(1.0)
            .css_classes(["usage"])
            .build();
        let status_line = hbox(8);
        status_line.add_css_class("status-line");
        status_line.append(&spinner);
        status_line.append(&working);
        status_line.append(&usage);

        let composer = Composer::new();
        let request = vbox(0);
        let state: Rc<RefCell<State>> = Rc::new_cyclic(|weak: &std::rc::Weak<RefCell<State>>| {
            // Fetches an attachment, or with `preview` an artifact's rendered page.
            let fetcher = |preview: bool| -> images::Fetch {
                let weak = weak.clone();
                Rc::new(move |attachment_id| {
                    let state = weak.clone();
                    // Asked while the transcript is drawn, with the state borrowed: it sends
                    // once that is done.
                    Box::pin(async move {
                        let target = state.upgrade().and_then(|state| {
                            let state = state.borrow();
                            state.sender.clone().zip(state.key.clone())
                        });
                        let Some((sender, key)) = target else {
                            return Err("This session is closed.".to_owned());
                        };
                        let command = CommandBody::GetAttachment {
                            session_id: key.session_id,
                            attachment_id,
                            preview,
                        };
                        match sender(key.host_id, command).await? {
                            CommandResult::Attachment { data, .. } => Ok(data.0),
                            _ => Err("The machine sent no image.".to_owned()),
                        }
                    })
                })
            };
            let fetch = fetcher(false);
            RefCell::new(State {
                key: None,
                session: Session::default(),
                machine_name: String::new(),
                paired: Vec::new(),
                accounts: Vec::new(),
                read_only: None,
                status: SessionStatus::Unknown,
                recent: Vec::new(),
                drawn: Vec::new(),
                expanded: Rc::default(),
                full: Rc::default(),
                drawn_prs: None,
                heads: Vec::new(),
                situation: Situation {
                    status: SessionStatus::Unknown,
                    retry_at: None,
                    accounts: Vec::new(),
                    machine: String::new(),
                    provider: None,
                    account_id: None,
                    dismissed: HashSet::new(),
                    waiting: HashSet::new(),
                },
                latest: false,
                acts_for: None,
                people: None,
                skills: Vec::new(),
                pending: Vec::new(),
                sent: 0,
                attached: Vec::new(),
                loading: 0,
                sends_when_loaded: false,
                drafts: HashMap::new(),
                returned: HashMap::new(),
                gallery: Gallery::new(Rc::clone(&fetch)),
                artifacts: crate::artifacts::Store::new(fetch),
                previews: crate::artifacts::Store::new(fetcher(true)),
                request: None,
                held: Vec::new(),
                taken_back: None,
                ages: Vec::new(),
                compact: false,
                sender: None,
                opener: None,
            })
        });
        let read_only = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["read-only"])
            .build();
        let bottom = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .vhomogeneous(false)
            .interpolate_size(true)
            .build();
        bottom.add_named(&composer.frame, Some("composer"));
        bottom.add_named(&request, Some("request"));
        bottom.add_named(&read_only, Some("read-only"));
        let bottom_column = vbox(0);
        bottom_column.add_css_class("bottom");
        let queue = QueueTray::new();
        bottom_column.append(&status_line);
        bottom_column.append(queue.widget());
        bottom_column.append(&bottom);

        let body = vbox(0);
        let blocks_of = Rc::clone(&state);
        let find = FindBar::new(
            Rc::new(move || {
                blocks_of
                    .borrow()
                    .drawn
                    .iter()
                    .filter_map(|(_, widget)| widget.clone())
                    .collect()
            }),
            &scroller,
        );
        let over = gtk::Overlay::builder()
            .child(&scroller)
            .vexpand(true)
            .build();
        over.add_overlay(find.widget());
        let marks_of = Rc::clone(&state);
        let checkpoints = CheckpointRail::new(
            Rc::new(move || {
                let state = marks_of.borrow();
                crate::checkpoints::checkpoints(&state.session.entries)
                    .into_iter()
                    .filter_map(|checkpoint| {
                        let widget = state.drawn.get(checkpoint.entry)?.1.clone()?;
                        Some((checkpoint, widget))
                    })
                    .collect()
            }),
            &scroller,
        );
        over.add_overlay(checkpoints.widget());
        body.append(&over);
        body.append(
            &adw::Clamp::builder()
                .maximum_size(860)
                .tightening_threshold(600)
                .child(&bottom_column)
                .build(),
        );
        let toasts = adw::ToastOverlay::new();
        let inspector = Inspector::new();
        let inspector_pane = adw::OverlaySplitView::builder()
            .sidebar_position(gtk::PackType::End)
            .sidebar(inspector.widget())
            .content(&body)
            .show_sidebar(false)
            // Over the transcript, which keeps its width.
            .collapsed(true)
            .min_sidebar_width(280.0)
            .max_sidebar_width(340.0)
            .build();
        toasts.set_child(Some(&inspector_pane));
        let inspect = gtk::ToggleButton::builder()
            .icon_name("sidebar-show-right-symbolic")
            .tooltip_text("Inspector")
            .build();
        inspect
            .bind_property("active", &inspector_pane, "show-sidebar")
            .sync_create()
            .build();
        header.pack_end(&inspect);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        let acts_for = adw::Banner::new("");
        view.add_top_bar(&acts_for);
        view.add_top_bar(
            &adw::Clamp::builder()
                .maximum_size(860)
                .tightening_threshold(600)
                .child(&prs)
                .build(),
        );
        view.set_content(Some(&toasts));
        let page = adw::NavigationPage::builder()
            .title("Session")
            .tag("session")
            .child(&view)
            .build();
        page.insert_action_group("session", Some(&actions));

        let offered = Rc::clone(&state);
        let skills = crate::skill_picker::SkillPicker::new(
            &composer.text,
            Rc::new(move || offered.borrow().skills.clone()),
        );
        composer.frame.prepend(skills.widget());

        let this = Self {
            skills,
            page,
            acts_for,
            title,
            status,
            actions,
            prs,
            toasts,
            scroller,
            earlier,
            transcript,
            streaming,
            status_line,
            working,
            spinner,
            usage,
            bottom,
            request,
            read_only,
            composer,
            find,
            checkpoints,
            inspector,
            inspector_pane,
            queue,
            state,
            follow: Rc::new(Cell::new(true)),
            viewer: Rc::default(),
            agent_page: Rc::default(),
        };
        let toaster = this.clone();
        this.queue
            .set_refused(Rc::new(move |message| toaster.toast(&message)));
        this.wire();
        this
    }

    pub fn page(&self) -> &adw::NavigationPage {
        &self.page
    }

    /// The session shown, if any.
    pub fn key(&self) -> Option<SessionKey> {
        self.state.borrow().key.clone()
    }

    /// Where commands go.
    pub fn set_sender(&self, sender: Sender) {
        self.queue.set_sender(Rc::clone(&sender));
        self.state.borrow_mut().sender = Some(sender);
    }

    /// What opens another session, from a task line.
    pub fn set_opener(&self, opener: Rc<dyn Fn(SessionKey)>) {
        self.state.borrow_mut().opener = Some(opener);
    }

    /// Narrow: the composer's controls show less, and the header says what they would.
    pub fn set_compact(&self, compact: bool) {
        self.state.borrow_mut().compact = compact;
        self.redraw_chrome();
        self.redraw_prs();
    }

    /// Forgets the session shown, which is gone.
    pub fn close(&self) {
        let mut state = self.state.borrow_mut();
        state.key = None;
        state.session = Session::default();
        state.attached.clear();
        drop(state);
        self.restore_prompt(PromptDraft::default());
    }

    fn restore_prompt(&self, draft: PromptDraft) {
        let buffer = self.composer.text.buffer();
        // Undo in the new session must never recover another session's text.
        buffer.begin_irreversible_action();
        buffer.set_text(&draft.text);
        buffer.end_irreversible_action();
        buffer.select_range(
            &buffer.iter_at_offset(draft.cursor),
            &buffer.iter_at_offset(draft.anchor),
        );
        self.state.borrow_mut().attached = draft.images;
        self.redraw_attached();
    }

    /// Shows `session` of `machine` as `key`, keeping what is drawn when it is the session
    /// shown already. `recent` are the models to offer. With `latest`, `session` is only the
    /// latest events of a session whose earlier ones are on their way.
    pub fn show(
        &self,
        key: &SessionKey,
        session: &Session,
        machine: &Machine,
        machines: &[Machine],
        recent: Vec<String>,
        latest: bool,
    ) {
        let mut next_draft = None;
        {
            let mut state = self.state.borrow_mut();
            if state.key.as_ref() != Some(key) {
                let buffer = self.composer.text.buffer();
                if let Some(previous) = state.key.clone()
                    && (buffer.char_count() != 0 || !state.attached.is_empty())
                {
                    let draft = PromptDraft {
                        text: buffer
                            .text(&buffer.start_iter(), &buffer.end_iter(), true)
                            .into(),
                        cursor: buffer.cursor_position(),
                        anchor: buffer.iter_at_mark(&buffer.selection_bound()).offset(),
                        images: std::mem::take(&mut state.attached),
                    };
                    state.drafts.insert(previous, draft);
                }
                next_draft = Some(state.drafts.remove(key).unwrap_or_default());
            }
            // The latest events and the whole session are drawn each from the start.
            if state.key.as_ref() != Some(key) || state.latest != latest {
                state.key = Some(key.clone());
                state.latest = latest;
                self.earlier.set_visible(latest);
                state.drawn.clear();
                state.pending.clear();
                state.loading = 0;
                state.sends_when_loaded = false;
                state.request = None;
                state.held.clear();
                state.taken_back = None;
                state.expanded.borrow_mut().clear();
                state.full.borrow_mut().clear();
                state.drawn_prs = None;
                state.situation.dismissed.clear();
                state.situation.waiting.clear();
                state.gallery.clear();
                state.artifacts.clear();
                state.previews.clear();
                // Another session's artifact or sub-agent does not stay open.
                let viewer = self.viewer.borrow().as_ref().map(|v| v.dialog().clone());
                let page = self
                    .agent_page
                    .borrow()
                    .as_ref()
                    .map(|p| p.dialog().clone());
                for dialog in [viewer, page].into_iter().flatten() {
                    dialog.force_close();
                }
                while let Some(child) = self.transcript.first_child() {
                    self.transcript.remove(&child);
                }
                self.follow.set(true);
            }
            let head = machine
                .sessions
                .iter()
                .find(|head| head.session_id == key.session_id);
            state.status = head.map_or(session.status, |head| head.status);
            state.heads.clone_from(&machine.sessions);
            state.situation.status = state.status;
            state.situation.retry_at = session.retry_at;
            state.situation.accounts.clone_from(&machine.accounts);
            state.situation.machine.clone_from(&machine.name);
            state.situation.provider.clone_from(&session.provider);
            state.situation.account_id.clone_from(&session.account_id);
            state.read_only = if !machine.hosts.is_empty() {
                Some(
                    "A hub's sessions are read-only here: open the session from its own machine to drive it.",
                )
            } else {
                match state.status {
                    SessionStatus::Archived => Some("This session is archived and read-only."),
                    SessionStatus::Moved => {
                        Some("This session moved to another machine and is read-only here.")
                    }
                    _ => None,
                }
            };
            state.machine_name.clone_from(&machine.name);
            state.paired = crate::secrets::Paired::of(machines);
            state.skills = crate::skill_picker::of_session(machine, &key.session_id);
            state.accounts.clone_from(&machine.accounts);
            state.recent = recent;
            // Prompts that joined the transcript are no longer pending.
            for entry in &session.entries[state.session.entries.len().min(session.entries.len())..]
            {
                if let crate::session::Entry::Item(item) = entry
                    && let ItemBody::UserMessage { text, .. } = &item.body
                    && let Some(at) = state.pending.iter().position(|p| p.text == *text)
                {
                    state.pending.remove(at);
                }
            }
            state.session = session.clone();
        }
        if let Some(draft) = next_draft {
            self.restore_prompt(draft);
        }
        let running = self.state.borrow().session.running();
        self.queue.show(key, machine, running);
        self.redraw_acts_for(machine);
        self.redraw_transcript();
        self.find.search();
        self.checkpoints.refresh();
        self.redraw_inspector();
        self.redraw_streaming();
        self.redraw_pages();
        self.redraw_bottom();
        self.redraw_chrome();
        self.redraw_prs();
        self.tick();
        if self.follow.get() {
            // Once laid out: the new items' size is not known yet.
            let adjustment = self.scroller.vadjustment();
            glib::idle_add_local_once(move || {
                adjustment.set_value(adjustment.upper() - adjustment.page_size());
            });
        }
    }

    /// Who the session's agents act for, its primary's for a child; set before [`Self::show`].
    pub fn set_acts_for(&self, acts_for: Option<herder_protocol::UserId>) {
        self.state.borrow_mut().acts_for = acts_for;
    }

    /// Shows the acts-for banner when the agents act for someone `machine` no longer has,
    /// asking it for its people when connected, and again as its connection or the user
    /// changes.
    // screen: acts-for
    fn redraw_acts_for(&self, machine: &Machine) {
        let connected = machine.connection == herder_client_core::ConnectionState::Connected;
        let (asking, sender) = {
            let mut state = self.state.borrow_mut();
            let Some(user) = state.acts_for.clone() else {
                state.people = None;
                drop(state);
                self.acts_for.set_revealed(false);
                return;
            };
            let key = (machine.host_id.clone(), connected, user.clone());
            let asking = connected && state.people.as_ref().is_none_or(|(asked, _)| *asked != key);
            if asking {
                state.people = Some((key, None));
            }
            let gone = state
                .people
                .as_ref()
                .and_then(|(_, people)| people.as_ref())
                .is_some_and(|people| !people.iter().any(|id| *id == user.as_str()));
            self.acts_for.set_title(&acts_for_title(&machine.name));
            self.acts_for.set_revealed(gone);
            (
                asking.then(|| state.people.clone()).flatten(),
                state.sender.clone(),
            )
        };
        let (Some((key, _)), Some(sender)) = (asking, sender) else {
            return;
        };
        let reply = sender(machine.host_id.clone(), CommandBody::ListPeople);
        let (view, name) = (self.clone(), machine.name.clone());
        glib::spawn_future_local(async move {
            let Ok(CommandResult::People { people }) = reply.await else {
                return;
            };
            let ids: Vec<String> = people.iter().map(|p| p.person_id.to_string()).collect();
            let user = key.2.clone();
            let gone = !ids.iter().any(|id| *id == user.as_str());
            {
                let mut state = view.state.borrow_mut();
                if state.people.as_ref().map(|(asked, _)| asked) != Some(&key) {
                    return;
                }
                state.people = Some((key, Some(ids)));
            }
            view.acts_for.set_title(&acts_for_title(&name));
            view.acts_for.set_revealed(gone);
        });
    }

    /// Whether the acts-for banner shows, and what it says.
    #[cfg(test)]
    pub fn acts_for_banner(&self) -> Option<String> {
        self.acts_for
            .is_revealed()
            .then(|| self.acts_for.title().to_string())
    }

    fn context<'a>(
        &'a self,
        state: &'a State,
        opener: &'a Rc<dyn Fn(SessionId)>,
        ask_failure: &'a Rc<dyn Fn(usize, Asked)>,
        artifacts: &'a crate::artifacts::Hooks,
        open_agent: &'a Rc<dyn Fn(ItemId)>,
        show_agents: &'a Rc<dyn Fn(SessionId)>,
    ) -> Context<'a> {
        Context {
            bottom: &self.bottom,
            session: &state.session,
            expanded: &state.expanded,
            full: &state.full,
            open_child: opener,
            gallery: &state.gallery,
            heads: &state.heads,
            situation: &state.situation,
            ask_failure,
            artifacts,
            open_agent,
            show_agents,
            agent: state.heads.iter().any(|head| {
                state.key.as_ref().map(|key| &key.session_id) == Some(&head.session_id)
                    && head.personal_agent.is_some()
            }),
            promote: self.promoter(),
        }
    }

    /// Promotes a helper of the open agent, on the agent's machine.
    fn promoter(&self) -> Rc<dyn Fn(SessionId)> {
        let view = self.clone();
        Rc::new(move |session_id| view.send(CommandBody::PromoteSession { session_id }))
    }

    /// What a failure's card asks: to close it, wait for the limit's reset, continue on
    /// another account, or send its prompt again.
    fn failure_asker(&self) -> Rc<dyn Fn(usize, Asked)> {
        let view = self.clone();
        Rc::new(move |at, asked| {
            let view = view.clone();
            // After the click: the card it came from is redrawn.
            glib::idle_add_local_once(move || view.answer_failure(at, asked));
        })
    }

    fn answer_failure(&self, at: usize, asked: Asked) {
        match asked {
            Asked::Close => {
                self.state.borrow_mut().situation.dismissed.insert(at);
            }
            Asked::Wait => {
                self.state.borrow_mut().situation.waiting.insert(at);
            }
            Asked::Retry(prompt) => self.resend(prompt),
            Asked::ContinueOn(account_id, resend) => {
                let account = self
                    .state
                    .borrow()
                    .accounts
                    .iter()
                    .find(|a| a.account_id == account_id)
                    .cloned();
                let sender = self.state.borrow().sender.clone();
                let (Some(account), Some(key), Some(sender)) = (account, self.key(), sender) else {
                    return;
                };
                let same = self.state.borrow().session.provider.as_ref() == Some(&account.provider);
                let switch = if same {
                    CommandBody::SwitchAccount {
                        session_id: key.session_id.clone(),
                        account_id,
                    }
                } else {
                    CommandBody::SwitchProvider {
                        session_id: key.session_id.clone(),
                        account_id,
                        model: None,
                    }
                };
                let view = self.clone();
                glib::spawn_future_local(async move {
                    match sender(key.host_id, switch).await {
                        Ok(_) => {
                            if let Some(prompt) = resend {
                                view.resend(prompt);
                            }
                        }
                        Err(message) => view.toast(&message),
                    }
                });
            }
        }
        self.redraw_transcript();
    }

    /// Redraws the inspector, while it shows.
    fn redraw_inspector(&self) {
        if !self.inspector_pane.shows_sidebar() {
            return;
        }
        let state = self.state.borrow();
        self.inspector.show(
            &state.session,
            &state.machine_name,
            &state.heads,
            &self.child_opener(),
        );
    }

    /// Sends `prompt` again, as the composer sends one.
    fn resend(&self, prompt: String) {
        let Some(key) = self.key() else { return };
        let pending = self.add_pending(&prompt, Vec::new());
        self.redraw_streaming();
        self.deliver_prompt(key, pending);
    }

    /// Shows a prompt as sent until it joins the transcript, or is refused.
    fn add_pending(&self, text: &str, images: Vec<Attached>) -> Rc<Pending> {
        let mut state = self.state.borrow_mut();
        let id = state.sent;
        state.sent += 1;
        let pending = Rc::new(Pending {
            id,
            text: text.to_owned(),
            images,
        });
        state.pending.push(Rc::clone(&pending));
        pending
    }

    fn child_opener(&self) -> Rc<dyn Fn(SessionId)> {
        let state = Rc::clone(&self.state);
        Rc::new(move |session_id| {
            let (opener, host_id) = {
                let state = state.borrow();
                (
                    state.opener.clone(),
                    state.key.as_ref().map(|key| key.host_id.clone()),
                )
            };
            if let (Some(opener), Some(host_id)) = (opener, host_id) {
                opener(SessionKey {
                    host_id,
                    session_id,
                });
            }
        })
    }

    /// What an artifact's card needs: the bytes, the viewer and toasts.
    fn artifact_hooks(&self, state: &State) -> crate::artifacts::Hooks {
        let view = self.clone();
        let toaster = self.clone();
        crate::artifacts::Hooks {
            store: state.artifacts.clone(),
            previews: state.previews.clone(),
            open: Rc::new(move |id| {
                let view = view.clone();
                // After the click, with the transcript's state free.
                glib::idle_add_local_once(move || view.open_artifact(id));
            }),
            toast: Rc::new(move |message| toaster.toast(&message)),
        }
    }

    /// The session's artifacts, oldest first.
    fn artifact_list(&self) -> Vec<crate::artifacts::Artifact> {
        self.state
            .borrow()
            .session
            .entries
            .iter()
            .filter_map(|entry| match entry {
                crate::session::Entry::Artifact(artifact) => Some(artifact.clone()),
                _ => None,
            })
            .collect()
    }

    /// Opens the viewer on the artifact `id`.
    pub fn open_artifact(&self, id: herder_protocol::AttachmentId) {
        let hooks = self.artifact_hooks(&self.state.borrow());
        let viewer = crate::artifacts::Viewer::open(&self.page, self.artifact_list(), id, hooks);
        let open = Rc::clone(&self.viewer);
        viewer.dialog().connect_closed(move |_| {
            open.borrow_mut().take();
        });
        self.viewer.replace(Some(viewer));
    }

    fn agents_shower(&self) -> Rc<dyn Fn(SessionId)> {
        let view = self.clone();
        Rc::new(move |child| {
            let view = view.clone();
            // After the click, with the transcript's state free.
            glib::idle_add_local_once(move || view.show_agents(&child));
        })
    }

    /// Opens the inspector on the session's agents, with `child`'s reports open.
    pub fn show_agents(&self, child: &SessionId) {
        self.inspector.open_agent(child);
        self.inspector_pane.set_show_sidebar(true);
        self.redraw_inspector();
    }

    fn agent_opener(&self) -> Rc<dyn Fn(ItemId)> {
        let view = self.clone();
        Rc::new(move |call| {
            let view = view.clone();
            glib::idle_add_local_once(move || view.open_agent(call));
        })
    }

    /// Opens the page of the sub-agent the call `call` ran.
    pub fn open_agent(&self, call: ItemId) {
        let page = crate::agents::AgentPage::open(&self.page, call);
        let open = Rc::clone(&self.agent_page);
        page.dialog().connect_closed(move |_| {
            open.borrow_mut().take();
        });
        self.agent_page.replace(Some(page));
        self.redraw_pages();
    }

    /// Keeps an open sub-agent's page and the viewer up to date with the session.
    fn redraw_pages(&self) {
        if let Some(viewer) = self.viewer.borrow().clone() {
            viewer.set_artifacts(self.artifact_list());
        }
        let Some(page) = self.agent_page.borrow().clone() else {
            return;
        };
        let opener = self.child_opener();
        let state = self.state.borrow();
        let asker = self.failure_asker();
        let (hooks, agents) = (self.artifact_hooks(&state), self.agent_opener());
        let shower = self.agents_shower();
        let cx = self.context(&state, &opener, &asker, &hooks, &agents, &shower);
        page.show(&cx);
    }

    /// Draws new entries and redraws those whose result, approval or state changed.
    fn redraw_transcript(&self) {
        let opener = self.child_opener();
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let mut drawn = std::mem::take(&mut state.drawn);
        let asker = self.failure_asker();
        let (hooks, agents) = (self.artifact_hooks(state), self.agent_opener());
        let shower = self.agents_shower();
        let cx = self.context(state, &opener, &asker, &hooks, &agents, &shower);
        let mut previous: Option<gtk::Widget> = None;
        for (at, entry) in cx.session.entries.iter().enumerate() {
            let signature = format!(
                "{}{}{}{}",
                transcript::signature(cx.session, entry),
                match &cx.session.entries[at] {
                    crate::session::Entry::Child { session_id, .. } if cx.agent => {
                        crate::personal_agent::helper_signature(session_id, cx.heads)
                    }
                    _ => crate::children::signature(&cx.session.entries, at, cx.heads),
                },
                crate::children::report_signature(&cx.session.entries, at, cx.heads),
                failure_signature(&cx, at),
            );
            if let Some((known, widget)) = drawn.get(at)
                && *known == signature
            {
                if widget.is_some() {
                    previous.clone_from(widget);
                }
                continue;
            }
            let widget = transcript::entry(&cx, entry);
            if let Some(widget) = &widget {
                self.transcript
                    .insert_child_after(widget, previous.as_ref());
                previous = Some(widget.clone());
            }
            match drawn.get_mut(at) {
                Some(slot) => {
                    if let Some(old) = &slot.1 {
                        self.transcript.remove(old);
                    }
                    *slot = (signature, widget);
                }
                None => drawn.push((signature, widget)),
            }
        }
        state.drawn = drawn;
    }

    /// Redraws the items streaming now and the prompts waiting to join the transcript.
    fn redraw_streaming(&self) {
        while let Some(child) = self.streaming.first_child() {
            self.streaming.remove(&child);
        }
        let opener = self.child_opener();
        let state = self.state.borrow();
        let asker = self.failure_asker();
        let (hooks, agents) = (self.artifact_hooks(&state), self.agent_opener());
        let shower = self.agents_shower();
        let cx = self.context(&state, &opener, &asker, &hooks, &agents, &shower);
        // A sub-agent's items show on its page.
        for item in cx
            .session
            .streaming
            .iter()
            .filter(|item| item.parent_call_id.is_none())
        {
            if let Some(widget) = transcript::item(&cx, item, true) {
                self.streaming.append(&widget);
            }
        }
        let running = state.session.running();
        // A prompt the machine queued shows in the tray instead.
        let queued = self.queue.texts();
        for pending in state.pending.iter().filter(|p| !queued.contains(&p.text)) {
            let badge = if running { "QUEUED" } else { "SENDING" };
            let images = (!pending.images.is_empty()).then(|| {
                let row = images::images_row();
                for image in &pending.images {
                    row.append(&images::opener(
                        &Thumb::message(&image.texture),
                        &image.texture,
                        image.image.data.0.len() as u64,
                    ));
                }
                row
            });
            self.streaming.append(&transcript::user_message(
                &pending.text,
                Some(badge),
                images.as_ref(),
            ));
        }
        self.streaming
            .set_visible(self.streaming.first_child().is_some());
    }

    /// The card of the first request waiting, or the composer, or why there is none.
    fn redraw_bottom(&self) {
        let (approval, question, read_only) = {
            let state = self.state.borrow();
            let session = &state.session;
            // Requests put to the user first; a user can answer the primary's too.
            let approval = session
                .approvals
                .iter()
                .find(|a| a.routed_to == Route::User)
                .or(session.approvals.first())
                .cloned();
            // Questions answered and held here are passed over; with every one held, the last
            // held is asked again, its answer to change.
            let held = state.held_ids();
            let open: Vec<_> = session
                .questions
                .iter()
                .filter(|q| !held.contains(&q.id))
                .collect();
            let question = open
                .iter()
                .find(|q| q.routed_to == Route::User)
                .or(open.first())
                .copied()
                .or_else(|| {
                    let last = held.last()?;
                    session.questions.iter().find(|q| &q.id == last)
                })
                .cloned();
            (approval, question, state.read_only)
        };
        if let Some(why) = read_only {
            self.read_only.set_label(why);
            self.bottom.set_visible_child_name("read-only");
            return;
        }
        let id = approval
            .as_ref()
            .map(|a| a.id.to_string())
            .or_else(|| question.as_ref().map(|q| q.id.to_string()));
        let shown = self.state.borrow().request.clone();
        if id.is_some() && id == shown {
            // The same request: only its age changed, which the tick redraws.
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.request.clone_from(&id);
            state.ages.clear();
        }
        while let Some(child) = self.request.first_child() {
            self.request.remove(&child);
        }
        let card = match (approval, question) {
            (Some(approval), _) if approval.secret_request.is_some() => {
                self.secret_request_card(&approval)
            }
            (Some(approval), _) => self.approval_card(&approval),
            (None, Some(question)) => self.question_card(&question),
            (None, None) => {
                self.bottom.set_visible_child_name("composer");
                return;
            }
        };
        self.request.append(&card);
        self.bottom.set_visible_child_name("request");
    }

    // screen: request-card
    fn approval_card(&self, approval: &PendingApproval) -> gtk::Box {
        let (tool, command, more) = {
            let state = self.state.borrow();
            let session = &state.session;
            let call = session.tool_call(&approval.tool_call_id);
            let tool = call.map_or_else(|| "tool".to_owned(), |(name, _)| name.to_owned());
            let command = call
                .map(|(name, input)| {
                    let (label, args) = crate::tools::summary(name, input, None, &session.worktree);
                    if crate::tools::kind(name) == crate::tools::Kind::Shell {
                        format!(
                            "$ {}",
                            crate::tools::in_worktree(
                                &crate::tools::command(input),
                                &session.worktree
                            )
                        )
                    } else {
                        format!("{label} {args}").trim().to_owned()
                    }
                })
                .filter(|command| !command.is_empty())
                .unwrap_or_else(|| approval.summary.clone());
            (tool, command, session.approvals.len() - 1)
        };
        // herder's own tools by their name alone: `store_secret`.
        let tool = tool.strip_prefix("mcp__herder__").unwrap_or(&tool);
        let card = self.card("△ approval", tool, approval.since, more);
        // An agent's `store_secret`: Allow stores the value on the hub, in the set picked.
        let store = match (&approval.secret, self.asked(&approval.id)) {
            (Some(secret), Some(asked)) => {
                let (ask, allow) = crate::secrets::store_ask(asked, secret.clone());
                card.append(&ask);
                Some(allow)
            }
            _ => {
                if command != approval.summary && !approval.summary.is_empty() {
                    card.append(&wrapped(&approval.summary, true));
                }
                card.append(&command_view(&command));
                None
            }
        };
        why(
            &card,
            approval.routed_to,
            approval.reason,
            approval.note.as_deref(),
        );

        let deny = gtk::Button::builder()
            .label("Deny")
            .tooltip_text("Deny (n)")
            .build();
        let allow = gtk::Button::builder()
            .label("Allow")
            .tooltip_text("Allow once (y)")
            .css_classes(["suggested-action"])
            .build();
        let buttons = hbox(9);
        let hint = gtk::Label::builder()
            .label("y allow · n deny")
            .hexpand(true)
            .xalign(0.0)
            .css_classes(["muted", "caption"])
            .build();
        buttons.append(&hint);
        buttons.append(&deny);
        buttons.append(&allow);
        card.append(&buttons);
        let answer = |decision| {
            let view = self.clone();
            let id = approval.id.clone();
            move || {
                let Some(key) = view.key() else { return };
                view.send(CommandBody::AnswerApproval {
                    session_id: key.session_id,
                    approval_id: id.clone(),
                    decision,
                });
            }
        };
        let on_allow: Rc<dyn Fn()> =
            store.unwrap_or_else(|| Rc::new(answer(ApprovalDecision::Allow)));
        let on_deny = answer(ApprovalDecision::Deny);
        let keys = gtk::ShortcutController::new();
        let allowing = Rc::clone(&on_allow);
        keys.add_shortcut(shortcut(gdk::Key::y, move || allowing()));
        keys.add_shortcut(shortcut(gdk::Key::n, on_deny.clone()));
        card.add_controller(keys);
        allow.connect_clicked(move |_| on_allow());
        deny.connect_clicked(move |_| on_deny());
        let focus = allow.clone();
        glib::idle_add_local_once(move || {
            focus.grab_focus();
        });
        card
    }

    /// Where an approval of the open session is asked, for a secret's card.
    fn asked(&self, approval_id: &herder_protocol::ApprovalId) -> Option<crate::secrets::Asked> {
        let state = self.state.borrow();
        let key = state.key.clone()?;
        Some(crate::secrets::Asked {
            sender: state.sender.clone()?,
            host_id: key.host_id,
            session_id: key.session_id,
            approval_id: approval_id.clone(),
            paired: state.paired.clone(),
        })
    }

    /// An agent's `request_secret`: the owner types or pastes the value, which goes to the hub.
    fn secret_request_card(&self, approval: &PendingApproval) -> gtk::Box {
        let (Some(secret), Some(asked)) =
            (approval.secret_request.clone(), self.asked(&approval.id))
        else {
            return self.approval_card(approval);
        };
        let age = gtk::Label::builder()
            .label(age(approval.since))
            .css_classes(["muted", "caption", "request-age"])
            .build();
        self.state
            .borrow_mut()
            .ages
            .push((age.clone(), approval.since));
        let decline = {
            let view = self.clone();
            let id = approval.id.clone();
            move || {
                let Some(key) = view.key() else { return };
                view.send(CommandBody::AnswerApproval {
                    session_id: key.session_id,
                    approval_id: id.clone(),
                    decision: ApprovalDecision::Deny,
                });
            }
        };
        let context = why_lines(
            approval.routed_to,
            approval.reason,
            approval.note.as_deref(),
        );
        crate::secrets::request_card(asked, secret, &age, decline, &context)
    }

    // screen: request-card
    fn question_card(&self, question: &PendingQuestion) -> gtk::Box {
        let (more, earlier, given, step) = {
            let state = self.state.borrow();
            let held = state.held_ids();
            let open = state
                .session
                .questions
                .iter()
                .filter(|q| !held.contains(&q.id))
                .count();
            let given = state
                .taken_back
                .iter()
                .chain(&state.held)
                .find(|(id, _)| *id == question.id)
                .map(|(_, answer)| answer.clone());
            let number = held
                .iter()
                .position(|id| *id == question.id)
                .unwrap_or(held.len())
                + 1;
            (
                open.saturating_sub(1),
                held.iter().any(|id| *id != question.id),
                given,
                (
                    number,
                    held.iter().filter(|id| **id != question.id).count() + open.max(1),
                ),
            )
        };
        let (card, back) = self.question_frame(question.since, more, step, earlier);
        card.append(&question_text(&question.text));
        why(
            &card,
            question.routed_to,
            question.reason,
            question.note.as_deref(),
        );
        let answer = {
            let view = self.clone();
            let id = question.id.clone();
            move |answer: Answer| view.answer_question(id.clone(), answer)
        };
        let keys = gtk::ShortcutController::new();
        if earlier {
            let view = self.clone();
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string("<Alt>Left"),
                Some(gtk::CallbackAction::new(move |_, _| {
                    view.take_back();
                    glib::Propagation::Stop
                })),
            ));
        }
        if !question.choices.is_empty() {
            let choices = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .css_classes(["boxed-list"])
                .build();
            for (at, choice) in question.choices.iter().enumerate() {
                let row = hbox(12);
                row.add_css_class("choice");
                let number = gtk::Label::builder()
                    .label((at + 1).to_string())
                    .valign(gtk::Align::Start)
                    .css_classes(["choice-number"])
                    .build();
                row.append(&number);
                row.append(&line_label(choice));
                // The choice given before Back brought the question again.
                if matches!(given, Some(Answer::Choice { index }) if usize::try_from(index).ok() == Some(at))
                {
                    row.add_css_class("chosen");
                    let mark = gtk::Image::from_icon_name("object-select-symbolic");
                    mark.set_hexpand(true);
                    mark.set_halign(gtk::Align::End);
                    mark.set_tooltip_text(Some("Your answer"));
                    row.append(&mark);
                }
                choices.append(&row);
                let index = u32::try_from(at).unwrap_or(u32::MAX);
                if let Some(key) = digit(at + 1) {
                    let answer = answer.clone();
                    keys.add_shortcut(shortcut(key, move || answer(Answer::Choice { index })));
                }
            }
            let picked = answer.clone();
            choices.connect_row_activated(move |_, row| {
                let index = u32::try_from(row.index()).unwrap_or(u32::MAX);
                picked(Answer::Choice { index });
            });
            card.append(&choices);
        }
        let entry = gtk::Entry::builder()
            .placeholder_text(if question.choices.is_empty() {
                "Type an answer"
            } else {
                "Or type an answer"
            })
            .hexpand(true)
            .build();
        if let Some(Answer::Text { text }) = &given {
            entry.set_text(text);
        }
        let send = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .tooltip_text("Answer")
            .css_classes(["circular", "suggested-action"])
            .valign(gtk::Align::Center)
            .build();
        let row = hbox(9);
        row.append(&entry);
        row.append(&send);
        card.append(&row);
        if let Some(back) = &back {
            let view = self.clone();
            back.connect_clicked(move |_| view.take_back());
        }
        let typed = {
            let entry = entry.clone();
            move || {
                let text = entry.text().trim().to_owned();
                if !text.is_empty() {
                    answer(Answer::Text { text });
                }
            }
        };
        let on_enter = typed.clone();
        entry.connect_activate(move |_| on_enter());
        send.connect_clicked(move |_| typed());
        card.add_controller(keys);
        let focus = if question.choices.is_empty() {
            entry.upcast::<gtk::Widget>()
        } else {
            card.clone().upcast()
        };
        focus.set_focusable(true);
        glib::idle_add_local_once(move || {
            focus.grab_focus();
        });
        card
    }

    /// A question card's frame and header: "Question", how far through its batch, its age,
    /// and Back when an earlier question of the batch has its answer held.
    fn question_frame(
        &self,
        since: Timestamp,
        more: usize,
        (number, of): (usize, usize),
        earlier: bool,
    ) -> (gtk::Box, Option<gtk::Button>) {
        let card = vbox(12);
        card.add_css_class("request");
        card.add_css_class("question-card");
        let header = hbox(8);
        let icon = gtk::Image::from_icon_name("dialog-question-symbolic");
        icon.add_css_class("request-mark");
        header.append(&icon);
        header.append(
            &gtk::Label::builder()
                .label("Question")
                .xalign(0.0)
                .css_classes(["heading"])
                .build(),
        );
        header.append(
            &gtk::Label::builder()
                .label(if of > 1 {
                    format!("{number} of {of}")
                } else if more > 0 {
                    format!("+{more} more")
                } else {
                    String::new()
                })
                .css_classes(["dim-label", "caption", "numeric"])
                .build(),
        );
        let age = gtk::Label::builder()
            .label(age(since))
            .hexpand(true)
            .xalign(1.0)
            .css_classes(["dim-label", "caption", "request-age"])
            .build();
        self.state.borrow_mut().ages.push((age.clone(), since));
        header.append(&age);
        let back = earlier.then(|| {
            let button = gtk::Button::builder()
                .child(
                    &adw::ButtonContent::builder()
                        .icon_name("go-previous-symbolic")
                        .label("Back")
                        .build(),
                )
                .tooltip_text("Back to the previous question (Alt+Left)")
                .css_classes(["flat", "question-back"])
                .valign(gtk::Align::Center)
                .build();
            header.append(&button);
            button
        });
        card.append(&header);
        (card, back)
    }

    /// Answers question `id`. One of a batch the agent asked together is held while others of
    /// it wait unanswered, and the card asks the next; the last sends the held ones, then itself.
    fn answer_question(&self, id: QuestionId, answer: Answer) {
        let Some(key) = self.key() else { return };
        let release = {
            let mut state = self.state.borrow_mut();
            state.taken_back = None;
            let mut held: Vec<_> = state
                .held_now()
                .into_iter()
                .filter(|(held, _)| *held != id)
                .collect();
            let session = &state.session;
            let waiting = session.approvals.is_empty()
                && session
                    .questions
                    .iter()
                    .any(|q| q.id != id && !held.iter().any(|(held, _)| *held == q.id));
            if waiting {
                held.push((id, answer));
                state.held = held;
                None
            } else {
                state.held.clear();
                held.push((id, answer));
                Some(held)
            }
        };
        let Some(answers) = release else {
            self.redraw_bottom();
            return;
        };
        for (question_id, answer) in answers {
            self.send(CommandBody::AnswerQuestion {
                session_id: key.session_id.clone(),
                question_id,
                answer,
                images: Vec::new(),
                files: Vec::new(),
            });
        }
    }

    /// Takes back the last answer held: its question is asked again, with that answer.
    fn take_back(&self) {
        {
            let mut state = self.state.borrow_mut();
            let mut held = state.held_now();
            let Some(last) = held.pop() else { return };
            state.held = held;
            state.taken_back = Some(last);
        }
        self.redraw_bottom();
    }

    /// A request card's frame and header: its kind, what it is about, and its age.
    fn card(&self, kind: &str, about: &str, since: Timestamp, more: usize) -> gtk::Box {
        let card = vbox(12);
        card.add_css_class("request");
        let header = hbox(8);
        header.append(
            &gtk::Label::builder()
                .label(kind)
                .css_classes(["request-kind"])
                .build(),
        );
        if !about.is_empty() {
            header.append(
                &gtk::Label::builder()
                    .label("·")
                    .css_classes(["muted"])
                    .build(),
            );
            header.append(
                &gtk::Label::builder()
                    .label(about)
                    .css_classes(["heading"])
                    .build(),
            );
        }
        let age = gtk::Label::builder()
            .label(age(since))
            .hexpand(true)
            .xalign(1.0)
            .css_classes(["muted", "caption", "request-age"])
            .build();
        self.state.borrow_mut().ages.push((age.clone(), since));
        header.append(&age);
        if more > 0 {
            header.append(
                &gtk::Label::builder()
                    .label(format!("+{more} more"))
                    .css_classes(["muted", "caption"])
                    .build(),
            );
        }
        card.append(&header);
        card
    }

    /// The header, the composer's controls and the status line, from the state.
    fn redraw_chrome(&self) {
        let state = self.state.borrow();
        let session = &state.session;
        // Hub is named, not its id: the login the proxy picks is not known here.
        let account = session
            .account_id
            .as_ref()
            .map(|id| {
                let hub = state
                    .accounts
                    .iter()
                    .any(|a| a.account_id == *id && a.hub_proxy);
                if hub {
                    "Hub".to_owned()
                } else {
                    id.to_string()
                }
            })
            .unwrap_or_default();
        self.page.set_title(&session.title());
        self.title.set_title(&session.title());
        let (glyph, word, class) = state_mark(state.status, session);
        self.status.set_label(&format!("{glyph} {word}"));
        self.status.set_css_classes(&[class, "caption-heading"]);
        // Narrow, the header has no room for the state beside the title: the subtitle says
        // it, with the model, which the composer then shows only as an icon.
        let subtitle = if state.compact {
            [format!("{glyph} {word}"), session.model.clone()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            [state.machine_name.as_str(), session.repo.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        };
        self.title.set_subtitle(&subtitle);
        self.status.set_visible(!state.compact);

        let c = &self.composer;
        c.account_label.set_label(if account.is_empty() {
            "account"
        } else {
            &account
        });
        c.model_label.set_label(if session.model.is_empty() {
            "default model"
        } else {
            &session.model
        });
        c.model.set_tooltip_text(Some(&format!(
            "Model: {}\nPermission mode: {}",
            session.model,
            mode_description(session.permission_mode)
        )));
        c.account
            .set_tooltip_text(Some(&format!("Account: {account}")));
        // Narrow, the account is an icon; the model's name stays, as it is what the row is for.
        c.account_label.set_visible(!state.compact);
        if let Some(image) = c.account.child().and_then(|b| b.first_child()) {
            image.set_visible(state.compact);
        }
        let running = session.running();
        c.stop.set_visible(running);
        c.placeholder.set_label(if running {
            "Queue a prompt for after this turn"
        } else {
            "Write a prompt"
        });
        self.fill_pickers(&state);

        // The account's busiest window, as the TUI's status line shows it.
        let usage = state
            .accounts
            .iter()
            .find(|a| Some(&a.account_id) == session.account_id.as_ref())
            .and_then(|a| {
                a.usage
                    .iter()
                    .max_by(|x, y| x.used_percent.total_cmp(&y.used_percent))
                    .map(|w| {
                        format!(
                            "{} {} {:.0}%",
                            a.account_id,
                            window_label(&w.window),
                            w.used_percent
                        )
                    })
            });
        self.usage.set_label(usage.as_deref().unwrap_or(""));
        self.status_line
            .set_visible((running || usage.is_some()) && state.read_only.is_none());
        self.spinner.set_spinning(running);
        self.spinner.set_visible(running);
        self.working.set_visible(running);
    }

    /// The session's PRs over the transcript, redrawn when they change; none, no list.
    fn redraw_prs(&self) {
        let (prs, compact, read_only) = {
            let state = self.state.borrow();
            (
                state.session.prs.clone(),
                state.compact,
                state.read_only.is_some(),
            )
        };
        if let Some(action) = self
            .actions
            .lookup_action("link-pr")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(!read_only);
        }
        let drawn = Some((prs.clone(), compact, read_only));
        if self.state.borrow().drawn_prs == drawn {
            return;
        }
        self.state.borrow_mut().drawn_prs = drawn;
        while let Some(child) = self.prs.first_child() {
            self.prs.remove(&child);
        }
        self.prs.set_visible(!prs.is_empty());
        if prs.is_empty() {
            return;
        }
        let unlink = (!read_only).then(|| {
            let view = self.clone();
            Rc::new(move |number| {
                if let Some(key) = view.key() {
                    view.send(CommandBody::UnlinkPr {
                        session_id: key.session_id,
                        number,
                    });
                }
            }) as crate::prs::Unlink
        });
        self.prs.append(&crate::prs::strip(&prs, compact, unlink));
    }

    /// Asks for a PR to link to the session, and links it.
    fn link_pr(&self) {
        let title = self.state.borrow().session.title();
        let view = self.clone();
        crate::prs::link_dialog(&self.page, &title, move |number| {
            if let Some(key) = view.key() {
                view.send(CommandBody::LinkPr {
                    session_id: key.session_id,
                    number,
                });
            }
        });
    }

    /// Updates what counts time: the turn's duration and the request's age.
    fn tick(&self) {
        let state = self.state.borrow();
        if let Some(started) = state.session.turn_started {
            let seconds = Timestamp::now().as_second() - started.as_second();
            self.working
                .set_label(&format!("working · {}", duration(seconds)));
        }
        for (label, since) in &state.ages {
            label.set_label(&age(*since));
        }
    }

    /// The account, model and mode pickers' rows.
    // screen: model-picker
    fn fill_pickers(&self, state: &State) {
        let c = &self.composer;
        let session = &state.session;
        while let Some(child) = c.accounts.first_child() {
            c.accounts.remove(&child);
        }
        let same: Vec<&Account> = state
            .accounts
            .iter()
            .filter(|a| Some(&a.provider) == session.provider.as_ref())
            .collect();
        let other: Vec<&Account> = state
            .accounts
            .iter()
            .filter(|a| Some(&a.provider) != session.provider.as_ref())
            .collect();
        if state.accounts.is_empty() {
            c.accounts.append(
                &gtk::Label::builder()
                    .label("This machine lists no accounts.")
                    .css_classes(["muted"])
                    .margin_top(12)
                    .margin_bottom(12)
                    .margin_start(12)
                    .margin_end(12)
                    .build(),
            );
        }
        for (heading, accounts) in [
            ("Same provider · the conversation continues", same),
            ("Other provider · replays the transcript", other),
        ] {
            if accounts.is_empty() {
                continue;
            }
            c.accounts.append(
                &gtk::Label::builder()
                    .label(heading)
                    .xalign(0.0)
                    .css_classes(["picker-heading"])
                    .build(),
            );
            // Hub first, the hub's logins apart under "Use a specific account" to pin one.
            let groups = crate::draft::account_groups(&accounts);
            let top: Vec<Account> = groups
                .iter()
                .flat_map(|g| g.top.iter().map(|a| (*a).clone()))
                .collect();
            let logins: Vec<Account> = groups
                .iter()
                .flat_map(|g| g.logins.iter().map(|a| (*a).clone()))
                .collect();
            c.accounts.append(&self.account_list(top, &logins, session));
            if !logins.is_empty() {
                let pinned = logins
                    .iter()
                    .any(|a| Some(&a.account_id) == session.account_id.as_ref());
                let expander = gtk::Expander::builder()
                    .label("Use a specific account")
                    .expanded(pinned)
                    .build();
                expander.set_child(Some(&self.account_list(logins.clone(), &logins, session)));
                c.accounts.append(&expander);
            }
        }

        if !c.model_entry.has_focus() {
            c.model_entry.set_text(&session.model);
        }
        while let Some(row) = c.models.first_child() {
            c.models.remove(&row);
        }
        for model in &state.recent {
            c.models
                .append(&picker_row(model, "", *model == session.model));
        }
        c.models.set_visible(!state.recent.is_empty());

        let mut row = c.modes.first_child();
        let mut at = 0;
        while let Some(widget) = row {
            if let Some(check) = widget.first_child().and_then(|b| b.last_child()) {
                check.set_opacity(if MODES.get(at) == Some(&session.permission_mode) {
                    1.0
                } else {
                    0.0
                });
            }
            at += 1;
            row = widget.next_sibling();
        }
    }

    /// A list of `accounts` to switch to, the current one checked, each with its busiest
    /// window; Hub says how many of the hub's `logins` it picks from.
    fn account_list(
        &self,
        accounts: Vec<Account>,
        logins: &[Account],
        session: &Session,
    ) -> gtk::ListBox {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        for account in &accounts {
            let current = Some(&account.account_id) == session.account_id.as_ref();
            let subtitle = if account.hub_proxy {
                crate::draft::hub_subtitle(
                    logins
                        .iter()
                        .filter(|a| a.provider == account.provider)
                        .count(),
                )
            } else {
                format!("{} · {}", account.account_id, account.provider.as_str())
            };
            let title = if account.hub_proxy {
                "Hub"
            } else {
                account.label.as_str()
            };
            let row = picker_row(title, &subtitle, current);
            if let Some(window) = account
                .usage
                .iter()
                .max_by(|x, y| x.used_percent.total_cmp(&y.used_percent))
            {
                let usage = gtk::Label::builder()
                    .label(format!(
                        "{} {:.0}%",
                        window_label(&window.window),
                        window.used_percent
                    ))
                    .css_classes(["usage"])
                    .build();
                row.insert_child_after(&usage, row.first_child().as_ref());
            }
            list.append(&row);
        }
        let view = self.clone();
        list.connect_row_activated(move |_, row| {
            let Some(account) = usize::try_from(row.index())
                .ok()
                .and_then(|at| accounts.get(at))
            else {
                return;
            };
            view.switch_account(account);
        });
        list
    }

    fn switch_account(&self, account: &Account) {
        self.composer.account.popdown();
        let (key, same, current) = {
            let state = self.state.borrow();
            (
                state.key.clone(),
                state.session.provider.as_ref() == Some(&account.provider),
                state.session.account_id.as_ref() == Some(&account.account_id),
            )
        };
        let Some(key) = key else { return };
        if current {
            return;
        }
        self.send(if same {
            CommandBody::SwitchAccount {
                session_id: key.session_id,
                account_id: account.account_id.clone(),
            }
        } else {
            CommandBody::SwitchProvider {
                session_id: key.session_id,
                account_id: account.account_id.clone(),
                model: None,
            }
        });
    }

    fn set_model(&self, model: &str) {
        self.composer.model.popdown();
        let model = model.trim();
        let Some(key) = self.key() else { return };
        if model.is_empty() || model == self.state.borrow().session.model {
            return;
        }
        self.send(CommandBody::SetModel {
            session_id: key.session_id,
            model: model.to_owned(),
        });
    }

    fn set_mode(&self, mode: PermissionMode) {
        self.composer.model.popdown();
        let Some(key) = self.key() else { return };
        if mode == self.state.borrow().session.permission_mode {
            return;
        }
        self.send(CommandBody::SetPermissionMode {
            session_id: key.session_id,
            mode,
        });
    }

    /// Sends the composer's text and images as a prompt. While an image is still loading it
    /// waits for it, so the text never goes without it.
    fn send_prompt(&self) {
        {
            let mut state = self.state.borrow_mut();
            if state.loading > 0 {
                state.sends_when_loaded = true;
                return;
            }
        }
        let buffer = self.composer.text.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        let text = text.trim();
        if text.is_empty() && self.state.borrow().attached.is_empty() {
            return;
        }
        let Some(key) = self.key() else { return };
        if self.state.borrow().read_only.is_some() {
            return;
        }
        let attached = {
            let mut state = self.state.borrow_mut();
            state.returned.remove(&key);
            std::mem::take(&mut state.attached)
        };
        let pending = self.add_pending(text, attached);
        buffer.set_text("");
        self.follow.set(true);
        self.redraw_streaming();
        self.redraw_attached();
        self.deliver_prompt(key, pending);
    }

    /// Counts an image that has started loading; Send waits for it.
    fn begin_load(&self) {
        self.state.borrow_mut().loading += 1;
    }

    /// Counts an image in, or failed: once the last is, a prompt whose Send waited for them
    /// goes, unless one failed, which leaves it in the composer with the failure's toast.
    fn end_load(&self, failed: bool) {
        let send = {
            let mut state = self.state.borrow_mut();
            state.loading = state.loading.saturating_sub(1);
            if failed {
                state.sends_when_loaded = false;
            }
            state.loading == 0 && std::mem::take(&mut state.sends_when_loaded)
        };
        if send {
            self.send_prompt();
        }
    }

    /// Adds an image to the next prompt once `loading` has it ready; why it cannot shows
    /// as a toast.
    fn attach(&self, loading: impl Future<Output = Result<Attached, String>> + 'static) {
        let view = self.clone();
        let key = self.key();
        self.begin_load();
        glib::spawn_future_local(async move {
            let loaded = loading.await;
            if view.key() != key {
                return;
            }
            let result = loaded.and_then(|attached| {
                let carried: usize = view
                    .state
                    .borrow()
                    .attached
                    .iter()
                    .map(|a| a.image.data.0.len())
                    .sum();
                if carried + attached.image.data.0.len() > MAX_PROMPT_ATTACHMENT_BYTES {
                    Err(format!(
                        "A prompt carries at most {} of images.",
                        images::size(MAX_PROMPT_ATTACHMENT_BYTES as u64)
                    ))
                } else {
                    Ok(attached)
                }
            });
            let failed = result.is_err();
            match result {
                Ok(attached) => {
                    view.state.borrow_mut().attached.push(attached);
                    view.redraw_attached();
                }
                Err(message) => view.toast(&message),
            }
            view.end_load(failed);
        });
    }

    /// Attaches the image files of `files`.
    fn attach_files(&self, files: Vec<gio::File>) {
        for file in files {
            self.attach(images::load_file(file));
        }
    }

    /// Attaches the clipboard's image or image files, if it holds any; whether it did.
    fn paste_images(&self) -> bool {
        let key = self.key();
        let clipboard = self.composer.text.clipboard();
        let formats = clipboard.formats();
        // Reading the clipboard counts as loading too, so Send waits for it.
        if formats.contains_type(gdk::FileList::static_type()) {
            let view = self.clone();
            self.begin_load();
            glib::spawn_future_local(async move {
                let files = clipboard
                    .read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT)
                    .await
                    .ok()
                    .and_then(|value| value.get::<gdk::FileList>().ok());
                if view.key() != key {
                    return;
                }
                let read = files.is_some();
                if let Some(files) = files {
                    view.attach_files(files.files());
                }
                view.end_load(!read);
            });
            return true;
        }
        if formats.contains_type(gdk::Texture::static_type()) {
            let view = self.clone();
            self.begin_load();
            glib::spawn_future_local(async move {
                let texture = clipboard.read_texture_future().await;
                if view.key() != key {
                    return;
                }
                let read = matches!(texture, Ok(Some(_)));
                match texture {
                    Ok(Some(texture)) => {
                        view.attach(async move { images::load_texture(&texture).await })
                    }
                    _ => view.toast("The clipboard's image cannot be read."),
                }
                view.end_load(!read);
            });
            return true;
        }
        false
    }

    /// Asks for image files to attach.
    fn pick_images(&self) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Images"));
        for media_type in herder_protocol::IMAGE_MEDIA_TYPES {
            filter.add_mime_type(media_type);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Attach images")
            .accept_label("Attach")
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let window = self.page.root().and_downcast::<gtk::Window>();
        let view = self.clone();
        let key = self.key();
        glib::spawn_future_local(async move {
            let Ok(files) = dialog.open_multiple_future(window.as_ref()).await else {
                // Dismissed.
                return;
            };
            if view.key() != key {
                return;
            }
            let files = (0..files.n_items())
                .filter_map(|at| files.item(at).and_downcast::<gio::File>())
                .collect();
            view.attach_files(files);
        });
    }

    /// Redraws the images waiting over the editor.
    fn redraw_attached(&self) {
        let c = &self.composer;
        while let Some(child) = c.images.first_child() {
            c.images.remove(&child);
        }
        let attached = self.state.borrow().attached.clone();
        for (at, image) in attached.iter().enumerate() {
            let thumb = images::opener(
                &Thumb::square(&image.texture, images::PENDING_SIDE),
                &image.texture,
                image.image.data.0.len() as u64,
            );
            let remove = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Remove")
                .halign(gtk::Align::End)
                .valign(gtk::Align::Start)
                .css_classes(["circular", "remove-image"])
                .build();
            let view = self.clone();
            remove.connect_clicked(move |_| {
                let mut state = view.state.borrow_mut();
                if at < state.attached.len() {
                    state.attached.remove(at);
                    if let Some(key) = state.key.clone()
                        && let Some(returned) = state.returned.get_mut(&key)
                    {
                        returned.image_removed(at);
                    }
                }
                drop(state);
                view.redraw_attached();
                view.composer.text.grab_focus();
            });
            let overlay = gtk::Overlay::builder().child(&thumb).build();
            overlay.add_overlay(&remove);
            c.images.append(&overlay);
        }
        c.images_row.set_visible(!attached.is_empty());
    }

    fn toast(&self, message: &str) {
        self.toasts.add_toast(
            adw::Toast::builder()
                .title(glib::markup_escape_text(message))
                .timeout(10)
                .build(),
        );
    }

    fn interrupt(&self) {
        if let Some(key) = self.key() {
            self.send(CommandBody::Interrupt {
                session_id: key.session_id,
            });
        }
    }

    /// Sends `command` to the session's machine; a refusal shows as a toast.
    fn send(&self, command: CommandBody) {
        let (sender, key) = {
            let state = self.state.borrow();
            (state.sender.clone(), state.key.clone())
        };
        let (Some(sender), Some(key)) = (sender, key) else {
            return;
        };
        let reply = sender(key.host_id, command);
        let view = self.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = reply.await {
                view.toast(&message);
            }
        });
    }

    /// Sends a prompt to `key`'s machine. The prompt waits on the transcript until it joins;
    /// a refusal takes it back off and puts it back as unsent, and says why.
    fn deliver_prompt(&self, key: SessionKey, pending: Rc<Pending>) {
        let sender = self.state.borrow().sender.clone();
        let Some(sender) = sender else {
            return;
        };
        let command = CommandBody::SendPrompt {
            session_id: key.session_id.clone(),
            text: pending.text.clone(),
            images: pending.images.iter().map(|a| a.image.clone()).collect(),
            files: Vec::new(),
        };
        let reply = sender(key.host_id.clone(), command);
        let view = self.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = reply.await {
                view.restore_refused(&key, &pending);
                view.toast(&message);
            }
        });
    }

    /// Takes a prompt the machine refused off the transcript and puts its text and images
    /// back as unsent: into the composer when its session is shown, ahead of anything typed
    /// or attached since, else into that session's draft. Those refused before it go ahead of
    /// it, as they were sent before it, whichever refusal came first.
    fn restore_refused(&self, key: &SessionKey, pending: &Rc<Pending>) {
        let shown = self.key().as_ref() == Some(key);
        let buffer = self.composer.text.buffer();
        let typed = buffer.text(&buffer.start_iter(), &buffer.end_iter(), true);
        let edit = {
            let mut state = self.state.borrow_mut();
            state.pending.retain(|p| !Rc::ptr_eq(p, pending));
            let state = &mut *state;
            let returned = state.returned.entry(key.clone()).or_default();
            if shown {
                // A prompt whose Send waits for its images would take this one along unasked.
                state.sends_when_loaded = false;
                Some(returned.add(
                    pending.id,
                    &pending.text,
                    pending.images.clone(),
                    &typed,
                    &mut state.attached,
                ))
            } else {
                let draft = state.drafts.entry(key.clone()).or_default();
                let (at, added) = returned.add(
                    pending.id,
                    &pending.text,
                    pending.images.clone(),
                    &draft.text,
                    &mut draft.images,
                );
                let mut chars = draft.text.chars();
                let before: String = chars.by_ref().take(at).collect();
                draft.text = format!("{before}{added}{}", chars.as_str());
                let shift = i32::try_from(added.chars().count()).unwrap_or(i32::MAX);
                let at = i32::try_from(at).unwrap_or(i32::MAX);
                for offset in [&mut draft.cursor, &mut draft.anchor] {
                    if *offset >= at {
                        *offset = offset.saturating_add(shift);
                    }
                }
                None
            }
        };
        if let Some((place, added)) = edit {
            if !added.is_empty() {
                let at = i32::try_from(place).unwrap_or(i32::MAX);
                buffer.begin_user_action();
                buffer.insert(&mut buffer.iter_at_offset(at), &added);
                buffer.end_user_action();
            }
            self.redraw_attached();
        }
        self.redraw_streaming();
    }

    fn wire(&self) {
        let comment = gio::SimpleAction::new("comment", Some(glib::VariantTy::STRING));
        let view = self.clone();
        comment.connect_activate(move |_, parameter| {
            if view.bottom.visible_child_name().as_deref() != Some("composer") {
                return;
            }
            let Some(text) = parameter.and_then(|value| value.str()) else {
                return;
            };
            let buffer = view.composer.text.buffer();
            let prefix = if buffer.char_count() == 0 {
                text.to_owned()
            } else {
                format!("{text}\n\n")
            };
            buffer.begin_user_action();
            buffer.insert(&mut buffer.start_iter(), &prefix);
            buffer.end_user_action();
            view.composer.text.grab_focus();
        });
        self.actions.add_action(&comment);
        let link = gio::SimpleAction::new("link-pr", None);
        let view = self.clone();
        link.connect_activate(move |_, _| view.link_pr());
        self.actions.add_action(&link);
        let view = self.clone();
        self.inspector_pane
            .connect_show_sidebar_notify(move |_| view.redraw_inspector());
        let find = gio::SimpleAction::new("find", None);
        let bar = self.find.clone();
        find.connect_activate(move |_, _| bar.open());
        self.actions.add_action(&find);
        // Ctrl+F finds, Ctrl+G and Shift+Ctrl+G step through the matches.
        let keys = gtk::ShortcutController::new();
        keys.set_scope(gtk::ShortcutScope::Managed);
        let bar = self.find.clone();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("<Control>f"),
            Some(gtk::CallbackAction::new(move |_, _| {
                bar.open();
                glib::Propagation::Stop
            })),
        ));
        for (trigger, by) in [("<Control>g", 1), ("<Shift><Control>g", -1)] {
            let bar = self.find.clone();
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(trigger),
                Some(gtk::CallbackAction::new(move |_, _| {
                    bar.step(by);
                    glib::Propagation::Stop
                })),
            ));
        }
        self.page.add_controller(keys);

        let c = &self.composer;
        // Enter sends, Shift+Enter (or Ctrl+J) adds a line.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let view = self.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            // Ctrl+V of an image attaches it; of text, the editor pastes it.
            if matches!(key, gdk::Key::v | gdk::Key::V)
                && modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                && view.paste_images()
            {
                return glib::Propagation::Stop;
            }
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            if enter
                && !modifiers
                    .intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK)
            {
                // Enter picks the skill a `$` mention offers first.
                if view.skills.is_open() {
                    return view.skills.key(key, modifiers);
                }
                view.send_prompt();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        c.text.add_controller(keys);
        let placeholder = c.placeholder.clone();
        c.text.buffer().connect_changed(move |buffer| {
            placeholder.set_visible(buffer.char_count() == 0);
        });
        let view = self.clone();
        c.send.connect_clicked(move |_| view.send_prompt());
        let view = self.clone();
        c.stop.connect_clicked(move |_| view.interrupt());
        let view = self.clone();
        c.attach.connect_clicked(move |_| view.pick_images());

        // Images and image files dropped anywhere on the view join the prompt; ahead of the
        // editor, which would take a file list as text.
        let drop = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
        drop.set_types(&[gdk::FileList::static_type(), gdk::Texture::static_type()]);
        drop.set_propagation_phase(gtk::PropagationPhase::Capture);
        let view = self.clone();
        drop.connect_enter(move |_, _, _| {
            if view.bottom.visible_child_name().as_deref() != Some("composer") {
                return gdk::DragAction::empty();
            }
            view.composer.frame.add_css_class("dropping");
            gdk::DragAction::COPY
        });
        let view = self.clone();
        drop.connect_leave(move |_| view.composer.frame.remove_css_class("dropping"));
        let view = self.clone();
        drop.connect_drop(move |_, value, _, _| {
            view.composer.frame.remove_css_class("dropping");
            if view.bottom.visible_child_name().as_deref() != Some("composer") {
                return false;
            }
            if let Ok(files) = value.get::<gdk::FileList>() {
                view.attach_files(files.files());
            } else if let Ok(texture) = value.get::<gdk::Texture>() {
                view.attach(async move { images::load_texture(&texture).await });
            } else {
                return false;
            }
            true
        });
        self.toasts.add_controller(drop);

        let view = self.clone();
        c.model_entry
            .connect_activate(move |entry| view.set_model(&entry.text()));
        let view = self.clone();
        c.models.connect_row_activated(move |_, row| {
            let model = view
                .state
                .borrow()
                .recent
                .get(usize::try_from(row.index()).unwrap_or(usize::MAX))
                .cloned();
            if let Some(model) = model {
                view.set_model(&model);
            }
        });
        let view = self.clone();
        c.modes.connect_row_activated(move |_, row| {
            if let Some(mode) = usize::try_from(row.index())
                .ok()
                .and_then(|at| MODES.get(at))
            {
                view.set_mode(*mode);
            }
        });

        // Follow new items while scrolled to the bottom. Only the user's scrolling decides
        // that: a value change that comes with a new size is the layout's.
        let adjustment = self.scroller.vadjustment();
        let size = Rc::new(Cell::new((0.0, 0.0)));
        let follow = Rc::clone(&self.follow);
        let known = Rc::clone(&size);
        adjustment.connect_value_changed(move |adj| {
            if known.get() == (adj.upper(), adj.page_size()) {
                follow.set(adj.value() + adj.page_size() >= adj.upper() - FOLLOW);
            }
        });
        let resized = {
            let follow = Rc::clone(&self.follow);
            move |adj: &gtk::Adjustment| {
                size.set((adj.upper(), adj.page_size()));
                if follow.get() {
                    adj.set_value(adj.upper() - adj.page_size());
                }
            }
        };
        let on_upper = resized.clone();
        adjustment.connect_upper_notify(move |adj| on_upper(adj));
        adjustment.connect_page_size_notify(move |adj| resized(adj));

        let view = self.clone();
        glib::timeout_add_seconds_local(1, move || {
            if view.page.is_mapped() {
                view.tick();
            }
            glib::ControlFlow::Continue
        });
    }

    #[cfg(test)]
    pub fn scroll_to_end(&self) {
        let adjustment = self.scroller.vadjustment();
        adjustment.set_value(adjustment.upper() - adjustment.page_size());
    }

    /// Attaches the image `data`, as a paste or a drop of it does.
    #[cfg(test)]
    pub fn attach_image(&self, data: Vec<u8>) {
        self.attach(images::load(data));
    }

    /// Has Send wait for an image on its way, as attaching one does until it loads.
    #[cfg(test)]
    pub fn hold_image_loading(&self) {
        self.begin_load();
    }

    /// Ends what [`Self::hold_image_loading`] began, as the image arriving does.
    #[cfg(test)]
    pub fn finish_image_loading(&self) {
        self.end_load(false);
    }

    /// Attaches the image file at `path`, as the file picker does.
    #[cfg(test)]
    pub fn attach_file(&self, path: &std::path::Path) {
        self.attach_files(vec![gio::File::for_path(path)]);
    }

    /// The images the next prompt carries, as their media types.
    #[cfg(test)]
    pub fn attached(&self) -> Vec<String> {
        let shown = self.composer.images_row.get_visible();
        let attached = self.state.borrow().attached.clone();
        assert_eq!(shown, !attached.is_empty(), "the row shows while any wait");
        attached.into_iter().map(|a| a.image.media_type).collect()
    }

    /// Clicks the remove button of the attached image `at`.
    #[cfg(test)]
    pub fn remove_attached(&self, at: usize) {
        let mut child = self.composer.images.first_child();
        for _ in 0..at {
            child = child.and_then(|c| c.next_sibling());
        }
        let overlay = child.expect("the image is attached");
        overlay
            .last_child()
            .and_downcast::<gtk::Button>()
            .expect("its remove button")
            .emit_clicked();
    }

    /// The thumbnails of the transcript's prompts: whether each shows its picture.
    #[cfg(test)]
    pub fn message_thumbs(&self) -> Vec<bool> {
        fn collect(widget: &gtk::Widget, out: &mut Vec<bool>) {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(thumb) = widget.downcast_ref::<Thumb>() {
                    out.push(thumb.has_picture());
                }
                collect(&widget, out);
                child = widget.next_sibling();
            }
        }
        let mut out = Vec::new();
        collect(self.transcript.upcast_ref(), &mut out);
        collect(self.streaming.upcast_ref(), &mut out);
        out
    }

    /// Clicks the transcript's first thumbnail that shows a picture.
    #[cfg(test)]
    pub fn open_image(&self) {
        fn find(widget: &gtk::Widget) -> Option<gtk::Button> {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && button.has_css_class("thumb-button")
                {
                    return Some(button.clone());
                }
                if let Some(found) = find(&widget) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        find(self.transcript.upcast_ref())
            .expect("a thumbnail")
            .emit_clicked();
    }

    /// Types `text` into the composer, without sending it.
    #[cfg(test)]
    pub fn type_prompt(&self, text: &str) {
        self.composer.text.buffer().set_text(text);
    }

    /// The height the composer's editor lays out at.
    #[cfg(test)]
    pub fn editor_height(&self) -> i32 {
        self.composer
            .text
            .parent()
            .map_or(0, |scroller| scroller.height())
    }

    /// The composer's controls row, left to right: each visible button's icon name.
    #[cfg(test)]
    pub fn composer_controls(&self) -> Vec<String> {
        let mut icons = Vec::new();
        let row = self
            .composer
            .attach
            .parent()
            .expect("attach is in the controls row");
        let mut child = row.first_child();
        while let Some(widget) = child {
            if widget.get_visible()
                && let Some(icon) = widget
                    .downcast_ref::<gtk::Button>()
                    .and_then(|button| button.icon_name())
            {
                icons.push(icon.to_string());
            }
            child = widget.next_sibling();
        }
        icons
    }

    /// How many menus the composer's controls row holds.
    #[cfg(test)]
    pub fn composer_menus(&self) -> usize {
        let row = self
            .composer
            .attach
            .parent()
            .expect("attach is in the controls row");
        let mut menus = 0;
        let mut child = row.first_child();
        while let Some(widget) = child {
            if widget.get_visible() && widget.is::<gtk::MenuButton>() {
                menus += 1;
            }
            child = widget.next_sibling();
        }
        menus
    }

    /// Whether the permission modes are picked in the model's popover.
    #[cfg(test)]
    pub fn modes_in_model_menu(&self) -> bool {
        let popover = self.composer.model.popover();
        self.composer
            .modes
            .ancestor(gtk::Popover::static_type())
            .is_some_and(|found| popover.is_some_and(|p| found == *p.upcast_ref::<gtk::Widget>()))
    }

    /// Types `text` into the composer and presses Enter.
    #[cfg(test)]
    pub fn submit(&self, text: &str) {
        self.composer.text.buffer().set_text(text);
        self.send_prompt();
    }

    /// The transcript itself, all of it, for a shot of it past what the window shows.
    #[cfg(test)]
    pub fn transcript_box(&self) -> &gtk::Box {
        &self.transcript
    }

    /// The transcript's widget with the style class `class`.
    #[cfg(test)]
    pub fn transcript_widget(&self, class: &str) -> Option<gtk::Widget> {
        let mut boxes: Vec<gtk::Box> = Vec::new();
        crate::window::find_all_for_test(self.transcript.upcast_ref(), &mut boxes);
        boxes
            .into_iter()
            .find(|b| b.has_css_class(class))
            .map(|b| b.upcast())
    }

    #[cfg(test)]
    pub fn queue_tray(&self) -> &QueueTray {
        &self.queue
    }

    #[cfg(test)]
    pub fn find_bar(&self) -> &FindBar {
        &self.find
    }

    #[cfg(test)]
    pub fn checkpoint_rail(&self) -> &CheckpointRail {
        &self.checkpoints
    }

    /// Opens the inspector, as its button does.
    #[cfg(test)]
    pub fn open_inspector(&self) -> &Inspector {
        self.inspector_pane.set_show_sidebar(true);
        &self.inspector
    }

    /// Activates the session's action `name`, as its menu item does.
    #[cfg(test)]
    pub fn activate(&self, name: &str) {
        self.actions.activate_action(name, None);
    }

    /// Clicks the button labelled `label` in the transcript.
    #[cfg(test)]
    pub fn click_in_transcript(&self, label: &str) {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(self.transcript.upcast_ref(), &mut buttons);
        buttons
            .into_iter()
            .find(|b| b.label().as_deref() == Some(label))
            .expect("the button")
            .emit_clicked();
    }

    /// The transcript's button whose tooltip starts with `tooltip`.
    #[cfg(test)]
    pub fn transcript_button(&self, tooltip: &str) -> gtk::Button {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(self.transcript.upcast_ref(), &mut buttons);
        buttons
            .into_iter()
            .find(|b| b.tooltip_text().is_some_and(|t| t.starts_with(tooltip)))
            .unwrap_or_else(|| panic!("a button {tooltip}"))
    }

    /// The items of each ⋯ menu in the transcript, in order.
    #[cfg(test)]
    pub fn transcript_menus(&self) -> Vec<Vec<String>> {
        let mut buttons: Vec<gtk::MenuButton> = Vec::new();
        crate::window::find_all_for_test(self.transcript.upcast_ref(), &mut buttons);
        buttons
            .iter()
            .filter_map(gtk::MenuButton::menu_model)
            .map(|menu| {
                (0..menu.n_items())
                    .filter_map(|at| {
                        menu.item_attribute_value(at, "label", None)
                            .and_then(|label| label.get::<String>())
                    })
                    .collect()
            })
            .collect()
    }

    /// The transcript's last blocks, from the latest prompt on, in a column of their own.
    #[cfg(test)]
    pub fn transcript_column(&self) -> gtk::Widget {
        let column = vbox(0);
        column.add_css_class("transcript");
        column.set_size_request(720, -1);
        let mut blocks = Vec::new();
        let mut child = self.transcript.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            blocks.push(widget);
        }
        let last_prompt = blocks
            .iter()
            .rposition(|b| b.has_css_class("user-message"))
            .unwrap_or(0);
        for block in &blocks[last_prompt..] {
            self.transcript.remove(block);
            column.append(block);
        }
        let window = gtk::Window::builder().child(&column).build();
        window.present();
        crate::screenshots::settle(std::time::Duration::from_millis(600));
        column.upcast()
    }

    #[cfg(test)]
    pub fn viewer(&self) -> Option<crate::artifacts::Viewer> {
        self.viewer.borrow().clone()
    }

    #[cfg(test)]
    pub fn agent_page(&self) -> Option<crate::agents::AgentPage> {
        self.agent_page.borrow().clone()
    }

    #[cfg(test)]
    pub fn bottom_child(&self) -> Option<String> {
        self.bottom.visible_child_name().map(Into::into)
    }

    #[cfg(test)]
    pub fn loading_earlier(&self) -> bool {
        self.earlier.is_visible()
    }

    #[cfg(test)]
    pub fn transcript_texts(&self) -> Vec<String> {
        let mut texts = transcript::texts(self.transcript.upcast_ref());
        texts.extend(transcript::texts(self.streaming.upcast_ref()));
        texts
    }

    #[cfg(test)]
    pub fn pr_texts(&self) -> Vec<String> {
        if !self.prs.get_visible() {
            return Vec::new();
        }
        transcript::texts(self.prs.upcast_ref())
    }

    /// The PR list's rows.
    #[cfg(test)]
    pub fn pr_rows(&self) -> Vec<gtk::ListBoxRow> {
        let mut rows = Vec::new();
        if let Some(list) = find::<gtk::ListBox>(self.prs.upcast_ref()) {
            let mut at = 0;
            while let Some(row) = list.row_at_index(at) {
                rows.push(row);
                at += 1;
            }
        }
        rows
    }

    #[cfg(test)]
    pub fn link_pr_for_test(&self) {
        self.page
            .activate_action("session.link-pr", None)
            .expect("the action is there");
    }

    #[cfg(test)]
    pub fn can_link_pr(&self) -> bool {
        self.actions
            .lookup_action("link-pr")
            .is_some_and(|action| action.is_enabled())
    }

    /// The button of the tool call whose line shows `text`.
    #[cfg(test)]
    fn tool_button(&self, text: &str) -> gtk::Button {
        fn shows(widget: &gtk::Widget, text: &str) -> bool {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if widget
                    .downcast_ref::<gtk::Label>()
                    .is_some_and(|label| label.text() == text)
                    || shows(&widget, text)
                {
                    return true;
                }
                child = widget.next_sibling();
            }
            false
        }
        fn find(widget: &gtk::Widget, text: &str) -> Option<gtk::Button> {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && button.has_css_class("tool-header")
                    && shows(&widget, text)
                {
                    return Some(button.clone());
                }
                if let Some(found) = find(&widget, text) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        find(self.transcript.upcast_ref(), text).expect("the tool call's row")
    }

    /// Clicks the row of the tool call whose line shows `text`, as expanding it does.
    #[cfg(test)]
    pub fn toggle_tool(&self, text: &str) {
        self.tool_button(text).emit_clicked();
    }

    #[cfg(test)]
    pub fn request_texts(&self) -> Vec<String> {
        transcript::texts(self.request.upcast_ref())
    }

    /// The pinned request card's box.
    #[cfg(test)]
    pub fn request_box(&self) -> gtk::Widget {
        self.request.clone().upcast()
    }

    /// Clicks the request card's button labelled `label`.
    #[cfg(test)]
    pub fn click(&self, label: &str) {
        fn find(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && button.label().as_deref() == Some(label)
                {
                    return Some(button.clone());
                }
                if let Some(found) = find(&widget, label) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        let root: &gtk::Widget = self.page.upcast_ref();
        find(root, label)
            .expect("the button is shown")
            .emit_clicked();
    }

    /// The request card shown, for its screenshot.
    #[cfg(test)]
    pub fn request_card(&self) -> Option<gtk::Widget> {
        self.request.first_child()
    }

    /// Types `text` in the secret card's value field and presses Enter.
    #[cfg(test)]
    pub fn enter_secret(&self, text: &str) {
        let field = find::<gtk::PasswordEntry>(self.request.upcast_ref()).expect("the value field");
        field.set_text(text);
        field.emit_by_name::<()>("activate", &[]);
    }

    /// Picks the set `set` from the secret card's menu or the store ask's list.
    #[cfg(test)]
    pub fn pick_secret_set(&self, set: &str) {
        if let Some(list) = find::<gtk::DropDown>(self.request.upcast_ref()) {
            let model = list.model().expect("the sets");
            let at = (0..model.n_items())
                .find(|&at| {
                    model
                        .item(at)
                        .and_downcast::<gtk::StringObject>()
                        .is_some_and(|item| item.string() == set)
                })
                .expect("the set is listed");
            list.set_selected(at);
            return;
        }
        let card = self.request.first_child().expect("the card");
        card.activate_action("secret.set", Some(&set.to_variant()))
            .expect("the set action");
    }

    /// Presses the question card's Back.
    #[cfg(test)]
    pub fn go_back(&self) {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(self.request.upcast_ref(), &mut buttons);
        let back = buttons
            .into_iter()
            .find(|button| button.has_css_class("question-back"))
            .expect("the Back button");
        back.emit_clicked();
    }

    /// Picks the question card's choice `at`, as a click on its row.
    #[cfg(test)]
    pub fn answer_choice(&self, at: i32) {
        let list = find::<gtk::ListBox>(self.request.upcast_ref()).expect("the choices");
        let row = list.row_at_index(at).expect("the choice");
        list.emit_by_name::<()>("row-activated", &[&row]);
    }

    /// Types `text` at the end of the prompt, as typing it does.
    #[cfg(test)]
    pub fn append_prompt(&self, text: &str) {
        let buffer = self.composer.text.buffer();
        buffer.insert(&mut buffer.end_iter(), text);
    }

    #[cfg(test)]
    pub fn prompt_buffer(&self) -> gtk::TextBuffer {
        self.composer.text.buffer()
    }

    /// The text kept as unsent for `key` while another session is shown, if any.
    #[cfg(test)]
    pub fn draft_text(&self, key: &SessionKey) -> Option<String> {
        self.state
            .borrow()
            .drafts
            .get(key)
            .map(|draft| draft.text.clone())
    }

    /// The prompt as typed.
    #[cfg(test)]
    pub fn prompt(&self) -> String {
        let buffer = self.composer.text.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    /// The skills a `$` mention offers now, when the list shows.
    #[cfg(test)]
    pub fn skills_offered(&self) -> Option<Vec<String>> {
        self.skills.offered()
    }

    /// Presses `key` in the prompt, as the skill list takes it.
    #[cfg(test)]
    pub fn press_in_prompt(&self, key: gdk::Key) {
        if self.skills.key(key, gdk::ModifierType::empty()) == glib::Propagation::Proceed
            && key == gdk::Key::Return
        {
            self.send_prompt();
        }
    }

    /// Types an answer in the question card and presses Enter.
    #[cfg(test)]
    pub fn answer_text(&self, text: &str) {
        let entry = find::<gtk::Entry>(self.request.upcast_ref()).expect("the answer entry");
        entry.set_text(text);
        entry.emit_activate();
    }

    #[cfg(test)]
    pub fn controls(&self) -> (String, String, String) {
        let c = &self.composer;
        (
            c.account_label.label().into(),
            c.model_label.label().into(),
            crate::integrations::mode_label(self.state.borrow().session.permission_mode).into(),
        )
    }

    #[cfg(test)]
    pub fn pick_account(&self, at: usize) {
        let accounts = self.state.borrow().accounts.clone();
        let mut ordered: Vec<&Account> = Vec::new();
        let provider = self.state.borrow().session.provider.clone();
        ordered.extend(
            accounts
                .iter()
                .filter(|a| Some(&a.provider) == provider.as_ref()),
        );
        ordered.extend(
            accounts
                .iter()
                .filter(|a| Some(&a.provider) != provider.as_ref()),
        );
        self.switch_account(ordered[at]);
    }

    #[cfg(test)]
    pub fn pick_model(&self, model: &str) {
        self.composer.model_entry.set_text(model);
        self.composer.model_entry.emit_activate();
    }

    #[cfg(test)]
    pub fn pick_mode(&self, mode: PermissionMode) {
        self.set_mode(mode);
    }
}

impl Composer {
    fn new() -> Self {
        let text = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(6)
            .bottom_margin(6)
            .left_margin(8)
            .right_margin(8)
            .build();
        let placeholder = gtk::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .can_target(false)
            .css_classes(["placeholder"])
            .build();
        let (account, account_label) = control("avatar-default-symbolic");
        let (model, model_label) = control("system-run-symbolic");
        model_label.set_ellipsize(pango::EllipsizeMode::Middle);
        model_label.set_max_width_chars(24);
        // A +, leading the controls row as the Mac's and the iPhone's do, far from Send.
        let attach = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text("Attach images (or paste or drop them)")
            .css_classes(["flat", "control"])
            .valign(gtk::Align::Center)
            .build();
        let images = hbox(6);
        let images_row = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&images)
            .css_classes(["attached"])
            .visible(false)
            .build();
        let send = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .tooltip_text("Send (Enter)")
            .css_classes(["circular", "suggested-action"])
            .valign(gtk::Align::Center)
            .build();
        let stop = gtk::Button::builder()
            .icon_name("media-playback-stop-symbolic")
            .tooltip_text("Stop the turn")
            .css_classes(["circular"])
            .valign(gtk::Align::Center)
            .build();

        let accounts = vbox(0);
        accounts.add_css_class("picker");
        account.set_popover(Some(&gtk::Popover::builder().child(&accounts).build()));

        let model_entry = gtk::Entry::builder()
            .placeholder_text("Model, in the provider's naming")
            .margin_start(12)
            .margin_end(12)
            .build();
        let models = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        let model_box = vbox(6);
        model_box.add_css_class("picker");
        model_box.append(
            &gtk::Label::builder()
                .label("Model")
                .xalign(0.0)
                .css_classes(["picker-heading"])
                .build(),
        );
        model_box.append(&model_entry);
        model_box.append(
            &gtk::Label::builder()
                .label("Recent")
                .xalign(0.0)
                .css_classes(["picker-heading"])
                .build(),
        );
        model_box.append(&models);
        let recent_heading = model_box.last_child().and_then(|w| w.prev_sibling());
        if let Some(heading) = recent_heading {
            models
                .bind_property("visible", &heading, "visible")
                .sync_create()
                .build();
        }
        let modes = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        for mode_value in MODES {
            modes.append(&picker_row(
                crate::integrations::mode_label(mode_value),
                mode_description(mode_value),
                false,
            ));
        }
        model_box.append(
            &gtk::Label::builder()
                .label("Permission mode")
                .xalign(0.0)
                .css_classes(["picker-heading"])
                .build(),
        );
        model_box.append(&modes);
        model.set_popover(Some(&gtk::Popover::builder().child(&model_box).build()));

        let mut composer = Self {
            frame: vbox(4),
            text,
            placeholder,
            images,
            images_row,
            attach,
            send,
            stop,
            account,
            account_label,
            accounts,
            model,
            model_label,
            model_entry,
            models,
            modes,
        };
        composer.frame = composer.build_frame();
        composer
    }

    /// The composer's frame: the images attached and the editor above its controls.
    fn build_frame(&self) -> gtk::Box {
        let frame = vbox(4);
        // The design system's composer: a card at the xl radius.
        frame.add_css_class("card");
        frame.add_css_class("ds-composer");
        frame.add_css_class("composer");
        frame.append(&self.images_row);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            // A scrollbar's own minimum would make an empty editor two lines tall: it
            // shows only once the prompt outgrows the editor.
            .vscrollbar_policy(gtk::PolicyType::External)
            .propagate_natural_height(true)
            // At least a line: without it the editor can lay out with no height at all, its
            // placeholder over the controls.
            .min_content_height(EDITOR_MIN_HEIGHT)
            .max_content_height(EDITOR_HEIGHT)
            .child(&self.text)
            .build();
        let grown = scroller.clone();
        let text = self.text.clone();
        self.text.buffer().connect_changed(move |_| {
            let (_, natural, _, _) = text.measure(gtk::Orientation::Vertical, text.width());
            grown.set_vscrollbar_policy(if natural > EDITOR_HEIGHT {
                gtk::PolicyType::Automatic
            } else {
                gtk::PolicyType::External
            });
        });
        let overlay = gtk::Overlay::builder().child(&scroller).build();
        overlay.add_overlay(&self.placeholder);
        frame.append(&overlay);
        let controls = hbox(2);
        controls.append(&self.attach);
        controls.append(&self.account);
        controls.append(&self.model);
        let spacer = gtk::Box::builder().hexpand(true).build();
        controls.append(&spacer);
        controls.append(&self.stop);
        controls.append(&self.send);
        let gap = gtk::Box::builder().width_request(4).build();
        controls.append(&gap);
        frame.append(&controls);
        frame
    }
}

/// The first widget of type `W` under `widget`.
#[cfg(test)]
fn find<W: IsA<gtk::Widget>>(widget: &gtk::Widget) -> Option<W> {
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if let Ok(found) = widget.clone().downcast::<W>() {
            return Some(found);
        }
        if let Some(found) = find(&widget) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// A composer control: a flat menu button with a label, and an icon shown in its place when
/// narrow; none for an empty `icon`.
fn control(icon: &str) -> (gtk::MenuButton, gtk::Label) {
    let label = gtk::Label::new(None);
    let content = hbox(6);
    if !icon.is_empty() {
        let image = gtk::Image::from_icon_name(icon);
        image.set_visible(false);
        content.append(&image);
    }
    content.append(&label);
    let button = gtk::MenuButton::builder()
        .child(&content)
        .always_show_arrow(true)
        .css_classes(["flat", "control"])
        .build();
    (button, label)
}

/// A picker row: title, an optional subtitle, and a check when it is the current choice.
fn picker_row(title: &str, subtitle: &str, current: bool) -> gtk::Box {
    let row = hbox(12);
    let text = vbox(2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    text.append(&gtk::Label::builder().label(title).xalign(0.0).build());
    if !subtitle.is_empty() {
        text.append(
            &gtk::Label::builder()
                .label(subtitle)
                .xalign(0.0)
                .wrap(true)
                .max_width_chars(36)
                .css_classes(["muted", "caption"])
                .build(),
        );
    }
    row.append(&text);
    let check = gtk::Image::from_icon_name("object-select-symbolic");
    check.set_valign(gtk::Align::Center);
    check.set_opacity(if current { 1.0 } else { 0.0 });
    row.append(&check);
    row
}

/// A request's command or diff, monospace, scrolling past [`REQUEST_LINES`].
fn command_view(command: &str) -> gtk::Widget {
    let label = wrapped(command, true);
    label.add_css_class("mono");
    let lines = i32::try_from(command.lines().count()).unwrap_or(i32::MAX);
    if lines <= REQUEST_LINES {
        label.add_css_class("command");
        return label.upcast();
    }
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(REQUEST_LINES * 18)
        .child(&label)
        .css_classes(["command"])
        .build();
    scroller.upcast()
}

/// What the acts-for banner says of `user`, gone from the machine `machine`.
/// The banner's words: the person is gone from the machine, so it names no one, nor their id.
fn acts_for_title(machine: &str) -> String {
    format!(
        "These agents act for someone who is no longer on {machine}. Send a prompt and they act \
         for you."
    )
}

/// Why a request is the user's, or that it went to the primary session first.
fn why(
    card: &gtk::Box,
    routed_to: Route,
    reason: Option<herder_protocol::EscalationReason>,
    note: Option<&str>,
) {
    for label in why_lines(routed_to, reason, note) {
        card.append(&label);
    }
}

/// [`why`]'s lines.
fn why_lines(
    routed_to: Route,
    reason: Option<herder_protocol::EscalationReason>,
    note: Option<&str>,
) -> Vec<gtk::Label> {
    let mut lines = Vec::new();
    if routed_to == Route::Primary {
        lines.push("Asked the primary session first; you can answer too.".to_owned());
    } else if let Some(reason) = reason {
        lines.push(format!("Escalated: {}.", reason_text(reason)));
    }
    if let Some(note) = note {
        lines.push(format!("The primary says: {}", first_line(note)));
    }
    lines
        .into_iter()
        .map(|line| {
            let label = wrapped(&line, false);
            label.add_css_class("muted");
            label
        })
        .collect()
}

fn shortcut(key: gdk::Key, action: impl Fn() + 'static) -> gtk::Shortcut {
    gtk::Shortcut::new(
        Some(gtk::KeyvalTrigger::new(key, gdk::ModifierType::empty())),
        Some(gtk::CallbackAction::new(move |_, _| {
            action();
            glib::Propagation::Stop
        })),
    )
}

fn digit(n: usize) -> Option<gdk::Key> {
    Some(match n {
        1 => gdk::Key::_1,
        2 => gdk::Key::_2,
        3 => gdk::Key::_3,
        4 => gdk::Key::_4,
        5 => gdk::Key::_5,
        6 => gdk::Key::_6,
        7 => gdk::Key::_7,
        8 => gdk::Key::_8,
        9 => gdk::Key::_9,
        _ => return None,
    })
}

/// How long ago `since` was, as a request's header says it.
fn age(since: Timestamp) -> String {
    format!(
        "asked {} ago",
        duration(Timestamp::now().as_second() - since.as_second())
    )
}

/// A limit window's short name, as the TUI's.
fn window_label(window: &str) -> String {
    match window {
        "five_hour" => "5h".to_owned(),
        "seven_day" | "weekly" => "week".to_owned(),
        "daily" => "day".to_owned(),
        other => other.replace('_', " "),
    }
}

/// A session's state as docs/tui-design.md §3.2 marks it: glyph, words and colour.
pub fn state_mark(
    status: SessionStatus,
    session: &Session,
) -> (&'static str, &'static str, &'static str) {
    let waiting_on_you = session.approvals.iter().any(|a| a.routed_to == Route::User)
        || session.questions.iter().any(|q| q.routed_to == Route::User);
    match status {
        SessionStatus::NeedsYou => ("◉", "needs you", "state-attention"),
        _ if waiting_on_you && status == SessionStatus::Running => {
            ("◉", "needs you", "state-attention")
        }
        SessionStatus::Error => ("✗", "error", "state-error"),
        SessionStatus::NeedsLogin => ("⚿", "needs login", "state-error"),
        SessionStatus::Running => ("●", "running", "state-running"),
        SessionStatus::WaitingForCapacity => ("◌", "waiting", "state-waiting"),
        SessionStatus::Idle => ("○", "idle", "state-idle"),
        SessionStatus::Archived => ("▪", "archived", "state-idle"),
        SessionStatus::Moved => ("→", "moved", "state-waiting"),
        SessionStatus::Unknown => ("·", "unknown", "state-idle"),
    }
}

/// The most of a pinned question's text the card shows before it scrolls, so the choices and
/// the answer field under it stay in view however long the question is.
pub const QUESTION_HEIGHT: i32 = 220;

/// A pinned question's text: whole when short, else scrolling in at most [`QUESTION_HEIGHT`],
/// at least about three lines, and scrolled to its end, where the question itself usually is;
/// the transcript above has it whole too.
fn question_text(text: &str) -> gtk::Widget {
    let body = transcript::assistant(text, false);
    // A short question is drawn whole: in a scroll, it was measured as if wrapped at the
    // narrowest width and left a band of space under it.
    if text.len() <= 280 && text.lines().count() <= 4 {
        body.add_css_class("question-text");
        return body.upcast();
    }
    let scroll = gtk::ScrolledWindow::builder()
        .child(&body)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(QUESTION_HEIGHT)
        .css_classes(["question-text"])
        .build();
    let adjustment = scroll.vadjustment();
    adjustment.connect_changed(|adjustment| {
        adjustment.set_value(adjustment.upper() - adjustment.page_size());
    });
    scroll.upcast()
}

/// What a failure's drawing depends on beyond its entry: whether it stands, repeats or was
/// closed, and where the session stands.
fn failure_signature(cx: &Context, at: usize) -> String {
    if !matches!(
        cx.session.entries.get(at),
        Some(crate::session::Entry::TurnFailed { .. })
    ) {
        return String::new();
    }
    let situation = cx.situation;
    format!(
        "{:?} {} {:?} {:?} {:?} {:?}",
        crate::failures::failure(&cx.session.entries, at, situation.dismissed.contains(&at)),
        situation.waiting.contains(&at),
        situation.status,
        situation.retry_at,
        situation.account_id,
        situation
            .accounts
            .iter()
            .map(|a| (
                &a.account_id,
                a.usage.iter().map(|w| w.used_percent).fold(0.0, f64::max)
            ))
            .collect::<Vec<_>>(),
    )
}
