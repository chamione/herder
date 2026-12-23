//! A session (`SessionView`): its header, the transcript streaming live, the request pinned
//! above the composer, and the composer; around them its parts ([`crate::session_parts`]), the
//! inspector ([`crate::inspector`]), its artifacts ([`crate::artifacts`]) and its secret
//! requests ([`crate::secrets`]).
//!
//! Long transcripts stay fast. Entries are only ever appended, so the transcript is a keyed
//! list of entry indices: an update adds rows for its new entries and touches no others, and a
//! streamed delta redraws only the streaming tail, which has a signal of its own. Only a window
//! of the latest entries is in the page (Show earlier widens it), and the browser skips laying
//! out and painting rows off screen (`content-visibility`).

use std::collections::{HashMap, HashSet};

use futures_util::FutureExt as _;
use futures_util::future::{AbortHandle, Abortable};
use herder_protocol::{
    Account, AccountId, Answer, ApprovalDecision, AttachmentId, CommandBody, HostId, Item,
    ItemBody, ItemId, PermissionMode, Provider, PullRequest, Role, Route, SessionHead, SessionId,
    SessionStatus, Timestamp, UserId,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::artifacts::{ArtifactCard, ArtifactViewer};
use crate::composer::{Attached, Composer, ModelPicker};
use crate::fetch::Attachments;
use crate::fleet;
use crate::inspector::{AgentPage, Inspector, SubAgentCard, Tab};
use crate::markdown;
use crate::passage_view::PassageComment;
use crate::secrets::{SecretRequestCard, SecretStoreAsk};
use crate::session::{
    Artifact, Entry, PendingApproval, PendingQuestion, Session, ToolApproval, duration, first_line,
    reason_text, tool_summary,
};
use crate::session_parts::{
    ActsFor, AgentsReported, CheckpointRail, ChildrenCard, FailureCard, FindBar, HelperCards,
    ImageViewer, LinkPrDialog, MessageImages, PrStrip, QueueTray,
};
use crate::terminal::TerminalPane;
use crate::transcript;

/// How many of the latest entries the transcript shows at first, and how many more each Show
/// earlier adds.
const WINDOW: usize = 150;

/// A session to open: the machine this browser reaches it through, and its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub via: HostId,
    pub session_id: SessionId,
}

/// What the header and the composer's controls show.
#[derive(Clone, Debug, PartialEq)]
struct Head {
    loaded: bool,
    title: String,
    status: SessionStatus,
    branch: String,
    model: String,
    account_id: Option<AccountId>,
    provider: Option<Provider>,
    mode: PermissionMode,
    running: bool,
    /// When a usage-limited turn is retried.
    retry_at: Option<Timestamp>,
}

impl Default for Head {
    fn default() -> Self {
        Self {
            loaded: false,
            title: String::new(),
            status: SessionStatus::Idle,
            branch: String::new(),
            model: String::new(),
            account_id: None,
            provider: None,
            mode: PermissionMode::Ask,
            running: false,
            retry_at: None,
        }
    }
}

/// A session as the view reads it, each part its own signal.
#[derive(Clone, Copy)]
pub(crate) struct Live {
    pub session: StoredValue<Session>,
    /// How many entries there are.
    pub len: RwSignal<usize>,
    /// The first entry the transcript shows.
    pub start: RwSignal<usize>,
    streaming: RwSignal<Vec<Item>>,
    approvals: RwSignal<Vec<PendingApproval>>,
    questions: RwSignal<Vec<PendingQuestion>>,
    head: RwSignal<Head>,
    /// Each tool call's result and approval, for its row, by the call's id.
    tools: StoredValue<HashMap<ItemId, ArcRwSignal<Tool>>>,
    /// Whether the transcript follows new output: it is scrolled to its end.
    pub following: RwSignal<bool>,
    /// Its pull requests, as they stand now.
    pub prs: RwSignal<Vec<PullRequest>>,
    /// The artifacts it published, oldest first.
    pub artifacts: RwSignal<Vec<Artifact>>,
    /// Who its agents act for.
    pub acts_for: RwSignal<Option<UserId>>,
}

impl Live {
    /// Whether a turn runs now.
    pub fn running(&self) -> Signal<bool> {
        let head = self.head;
        Signal::derive(move || head.with(|head| head.running))
    }

    /// Where the session stands.
    pub fn status(&self) -> Signal<SessionStatus> {
        let head = self.head;
        Signal::derive(move || head.with(|head| head.status))
    }

    /// When a usage-limited turn is retried.
    pub fn retry_at(&self) -> Signal<Option<Timestamp>> {
        let head = self.head;
        Signal::derive(move || head.with(|head| head.retry_at))
    }

    /// The session's provider and account now.
    pub fn account(&self) -> Signal<(Option<Provider>, Option<AccountId>)> {
        let head = self.head;
        Signal::derive(move || head.with(|head| (head.provider.clone(), head.account_id.clone())))
    }

    /// Shows the entry `at`: widens the window to it, stops following the end, and scrolls it
    /// into view once it is drawn.
    pub fn reveal(&self, at: usize) {
        if at < self.start.get_untracked() {
            self.start.set(at);
        }
        self.following.set(false);
        request_animation_frame(move || {
            let found = document()
                .query_selector(&format!(".transcript [data-entry=\"{at}\"]"))
                .ok()
                .flatten();
            if let Some(el) = found {
                el.scroll_into_view_with_bool(true);
                if let Some(scroller) = el.closest(".transcript").ok().flatten() {
                    scroller.set_scroll_top(scroller.scroll_top() - 48);
                }
            }
        });
    }
}

/// What the session view shows beside the transcript, each its own signal.
#[derive(Clone, Copy)]
pub(crate) struct Ui {
    /// Find, when it is open: what it looks for.
    pub find: RwSignal<Option<String>>,
    /// The entry find is on.
    pub found: RwSignal<Option<usize>>,
    /// The inspector, when it is open, on which page.
    pub inspector: RwSignal<Option<Tab>>,
    /// The child the inspector's Agents page has open.
    pub agent: RwSignal<Option<SessionId>>,
    /// The artifact the viewer shows.
    pub viewer: RwSignal<Option<AttachmentId>>,
    /// The image the image viewer shows: its URL and size in bytes.
    pub image: RwSignal<Option<(String, u64)>>,
    /// The sub-agent whose page is open, by its call.
    pub sub_agent: RwSignal<Option<ItemId>>,
    /// Failed turns whose card the person closed, by entry.
    pub dismissed: RwSignal<HashSet<usize>>,
    /// Failed turns the person chose to wait out, by entry.
    pub waiting: RwSignal<HashSet<usize>>,
    /// Whether the dialog linking a pull request is open.
    pub link_pr: RwSignal<bool>,
    /// How far the transcript is scrolled, in pixels.
    pub scroll: RwSignal<i32>,
}

impl Ui {
    fn new() -> Self {
        Self {
            find: RwSignal::new(None),
            found: RwSignal::new(None),
            inspector: RwSignal::new(None),
            agent: RwSignal::new(None),
            viewer: RwSignal::new(None),
            image: RwSignal::new(None),
            sub_agent: RwSignal::new(None),
            dismissed: RwSignal::new(HashSet::new()),
            waiting: RwSignal::new(HashSet::new()),
            link_pr: RwSignal::new(false),
            scroll: RwSignal::new(0),
        }
    }
}

/// An open session, as its parts work with it.
#[derive(Clone, Copy)]
pub(crate) struct Here {
    pub live: Live,
    pub ui: Ui,
    pub files: Attachments,
    /// Sends a command to the session's machine; what went wrong shows above the composer.
    pub send: Callback<CommandBody>,
    /// Opens another session.
    pub open: Callback<Opened>,
    /// The sessions of the machine the session is reached through.
    pub heads: Memo<Vec<SessionHead>>,
    /// That machine's name and accounts.
    pub machine: Memo<Option<(String, Vec<Account>)>>,
    pub via: StoredValue<HostId>,
    pub session_id: StoredValue<SessionId>,
    pub ctx: StoredValue<Ctx>,
    /// What went wrong, shown above the composer.
    pub error: RwSignal<Option<String>>,
}

impl Here {
    /// The session's own head, as its machine lists it.
    pub fn own(&self) -> Signal<Option<SessionHead>> {
        let (heads, id) = (self.heads, self.session_id);
        Signal::derive(move || {
            let id = id.get_value();
            heads.with(|heads| heads.iter().find(|head| head.session_id == id).cloned())
        })
    }

    /// The head of the session `id`, as the machine lists it.
    pub fn head_of(&self, id: &SessionId) -> Option<SessionHead> {
        self.heads
            .with(|heads| heads.iter().find(|head| &head.session_id == id).cloned())
    }

    /// Opens the session `id` on the same machine.
    pub fn open_session(&self, id: SessionId) {
        self.open.run(Opened {
            via: self.via.get_value(),
            session_id: id,
        });
    }
}

/// A tool call's result, once it came, and its approval, when one was asked.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tool {
    result: Option<(String, bool)>,
    approval: Option<ToolApproval>,
}

impl Live {
    fn new() -> Self {
        Self {
            session: StoredValue::new(Session::default()),
            len: RwSignal::new(0),
            start: RwSignal::new(0),
            streaming: RwSignal::new(Vec::new()),
            approvals: RwSignal::new(Vec::new()),
            questions: RwSignal::new(Vec::new()),
            head: RwSignal::new(Head::default()),
            tools: StoredValue::new(HashMap::new()),
            following: RwSignal::new(true),
            prs: RwSignal::new(Vec::new()),
            artifacts: RwSignal::new(Vec::new()),
            acts_for: RwSignal::new(None),
        }
    }

    /// The signal of the tool call `id`'s row.
    fn tool(&self, id: &ItemId) -> ArcRwSignal<Tool> {
        if let Some(tool) = self.tools.with_value(|tools| tools.get(id).cloned()) {
            return tool;
        }
        let tool = ArcRwSignal::new(Tool::default());
        self.tools
            .update_value(|tools| drop(tools.insert(id.clone(), tool.clone())));
        tool
    }

    /// Folds in `update` and sets what changed.
    fn apply(&self, update: &herder_client_core::SessionUpdate) {
        let before = self.len.get_untracked();
        self.session.update_value(|session| session.apply(update));
        let (len, head, approvals, questions, results, states, prs, artifacts, acts_for) =
            self.session.with_value(|session| {
                let results: Vec<(ItemId, (String, bool))> = session.entries[before..]
                    .iter()
                    .filter_map(|entry| match entry {
                        Entry::Item(Item {
                            body:
                                ItemBody::ToolResult {
                                    call_id,
                                    output,
                                    is_error,
                                },
                            ..
                        }) => Some((call_id.clone(), (output.clone(), *is_error))),
                        _ => None,
                    })
                    .collect();
                (
                    session.entries.len(),
                    Head {
                        loaded: session.loaded,
                        title: session.title(),
                        status: session.status,
                        branch: session.branch.clone(),
                        model: session.model.clone(),
                        account_id: session.account_id.clone(),
                        provider: session.provider.clone(),
                        mode: session.permission_mode,
                        running: session.running(),
                        retry_at: session.retry_at,
                    },
                    session.approvals.clone(),
                    session.questions.clone(),
                    results,
                    session.tool_approvals.clone(),
                    session.prs.clone(),
                    session.entries[before..]
                        .iter()
                        .filter_map(|entry| match entry {
                            Entry::Artifact(artifact) => Some(artifact.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                    session.acts_for.clone(),
                )
            });
        for (call, result) in results {
            self.tool(&call).update(|tool| tool.result = Some(result));
        }
        for (call, state) in states {
            let tool = self.tool(&call);
            if tool.with_untracked(|tool| tool.approval) != Some(state) {
                tool.update(|tool| tool.approval = Some(state));
            }
        }
        if before == 0 {
            self.start.set(len.saturating_sub(WINDOW));
        } else if self.following.get_untracked() && len - self.start.get_untracked() > 2 * WINDOW {
            // Following the end, the page keeps only the latest window.
            self.start.set(len - WINDOW);
        }
        if len != before {
            self.len.set(len);
        }
        if update.streaming != self.streaming.with_untracked(Clone::clone) {
            self.streaming.set(update.streaming.clone());
        }
        set_if_changed(self.head, head);
        set_if_changed(self.approvals, approvals);
        set_if_changed(self.questions, questions);
        set_if_changed(self.prs, prs);
        set_if_changed(self.acts_for, acts_for);
        if !artifacts.is_empty() {
            self.artifacts.update(|known| known.extend(artifacts));
        }
    }
}

fn set_if_changed<T: PartialEq + Send + Sync + 'static>(signal: RwSignal<T>, value: T) {
    if signal.with_untracked(|now| *now != value) {
        signal.set(value);
    }
}

/// One session, streaming live while the view is open. `back` folds back to the list in a
/// narrow window; `open` opens another session, a child of this one.
// screen: session
#[component]
pub fn SessionView(
    ctx: Ctx,
    opened: Opened,
    back: Callback<()>,
    open: Callback<Opened>,
) -> impl IntoView {
    let live = Live::new();
    let ui = Ui::new();
    let failed = RwSignal::new(None::<String>);
    let client = ctx.client.clone();
    let Opened { via, session_id } = opened.clone();
    let _ = client.show_sessions(via.clone(), vec![session_id.clone()]);
    let (abort, registration) = AbortHandle::new_pair();
    let watched = client.clone();
    let (host, id) = (via.clone(), session_id.clone());
    spawn_local(
        Abortable::new(
            async move {
                let subscription = match watched.subscribe_session(host, id) {
                    Ok(subscription) => subscription,
                    Err(err) => return failed.set(Some(err.to_string())),
                };
                while let Some(update) = subscription.next().await {
                    live.apply(&update);
                }
            },
            registration,
        )
        .map(drop),
    );
    let hidden = (client.clone(), via.clone());
    on_cleanup(move || {
        abort.abort();
        let _ = hidden.0.show_sessions(hidden.1, Vec::new());
    });

    // Sends `command` to the session's machine, showing what went wrong.
    let error = RwSignal::new(None::<String>);
    let sender = (client.clone(), via.clone());
    let send = Callback::new(move |command: CommandBody| {
        let (client, via) = sender.clone();
        spawn_local(async move {
            if let Err(err) = client.send(via, command).await {
                error.set(Some(err.to_string()));
            }
        });
    });

    let machine = Memo::new({
        let via = via.clone();
        move |_| {
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .find(|m| m.host_id == via)
                    .map(|m| (m.name.clone(), m.accounts.clone()))
            })
        }
    });
    let heads = Memo::new({
        let via = via.clone();
        move |_| {
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .find(|m| m.host_id == via)
                    .map(|m| m.sessions.clone())
                    .unwrap_or_default()
            })
        }
    });
    // The title the machine lists the session with, once it has one.
    let listed = Memo::new({
        let session_id = session_id.clone();
        move |_| {
            heads.with(|heads| {
                heads
                    .iter()
                    .find(|head| head.session_id == session_id)
                    .and_then(|head| head.title.clone())
                    .filter(|title| !title.trim().is_empty())
            })
        }
    });
    let here = Here {
        live,
        ui,
        files: Attachments::new(client.clone(), via.clone(), session_id.clone()),
        send,
        open,
        heads,
        machine,
        via: StoredValue::new(via.clone()),
        session_id: StoredValue::new(session_id.clone()),
        ctx: StoredValue::new(ctx.clone()),
        error,
    };
    let side = move || ui.inspector.with(Option::is_some);

    // A shell in the session's worktree, in place of the transcript: for the machine's owners
    // only, and never through a hub, whose sessions run elsewhere.
    let owner = Memo::new({
        let via = via.clone();
        move |_| {
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .any(|m| m.host_id == via && m.role == Some(Role::Owner) && m.hosts.is_empty())
            })
        }
    });
    let terminal = RwSignal::new(false);
    let shows_terminal = move || terminal.get() && owner.get();
    let pane = (ctx.clone(), via.clone(), session_id.clone());

    // A comment on a passage of the transcript, on its way to the composer.
    let commented = RwSignal::new(None::<String>);
    let comment = Callback::new(move |text: String| commented.set(Some(text)));
    view! {
        <div class="session-view" class:with-inspector=side class:terminal-open=shows_terminal data-session=session_id.to_string()>
            <div class="session-main">
                <SessionHeader here=here listed=listed back=back owner=owner terminal=terminal />
                <ActsFor here=here />
                <FindBar here=here />
                {move || failed.get().map(|why| view! { <p class="error session-error">{why}</p> })}
                <Show when=shows_terminal>
                    <TerminalPane ctx=pane.0.clone() host=pane.1.clone() session_id=pane.2.clone() />
                </Show>
                <div class="transcript-frame">
                    <Transcript here=here comment=comment />
                    <CheckpointRail here=here />
                </div>
                <div class="session-foot">
                    <PrStrip here=here />
                    <QueueTray here=here />
                    <RequestCard here=here />
                    <SessionComposer
                        ctx=ctx.clone()
                        live=live
                        opened=opened.clone()
                        machine=machine
                        error=error
                        send=send
                        comment=commented
                    />
                </div>
            </div>
            <Show when=side>
                <Inspector here=here />
            </Show>
            <ArtifactViewer here=here />
            <ImageViewer here=here />
            <AgentPage here=here />
            <LinkPrDialog here=here />
        </div>
    }
}

/// The header: Back in a narrow window, the title, the status line with the machine and the
/// branch, find, the inspector and linking a pull request, and for an owner, the terminal.
#[component]
fn SessionHeader(
    here: Here,
    listed: Memo<Option<String>>,
    back: Callback<()>,
    owner: Memo<bool>,
    terminal: RwSignal<bool>,
) -> impl IntoView {
    let (head, machine, ui) = (here.live.head, here.machine, here.ui);
    let title = move || {
        listed.get().unwrap_or_else(|| {
            head.with(|head| {
                if head.loaded {
                    head.title.clone()
                } else {
                    "Loading…".to_owned()
                }
            })
        })
    };
    let status = move || head.with(|head| head.status);
    let machine_name = move || machine.with(|m| m.as_ref().map(|m| m.0.clone()));
    let more = RwSignal::new(false);
    let toggle_inspector = move |_| {
        ui.inspector.update(|open| {
            *open = match open {
                Some(_) => None,
                None => Some(Tab::Activity),
            }
        });
    };
    view! {
        <header class="pane-header session-header">
            <button class="back" on:click=move |_| back.run(())>
                <span aria-hidden="true">"‹ "</span>
                "Back"
            </button>
            <div class="session-heading">
                <h1>{title}</h1>
                <p class="status-line secondary-text">
                    <span class=move || format!("glyph {}", fleet::status_class(status())) aria-hidden="true"></span>
                    <span class="session-state">{move || fleet::status_text(status())}</span>
                    {move || machine_name().map(|name| format!(" · {name}"))}
                    {move || {
                        let branch = head.with(|head| head.branch.clone());
                        (!branch.is_empty()).then(|| view! { <span class="branch mono">{format!(" · {branch}")}</span> })
                    }}
                </p>
            </div>
            <div class="header-actions">
                <Show when=move || owner.get()>
                    <button
                        class="secondary terminal-toggle"
                        data-action="terminal"
                        aria-pressed=move || terminal.get().to_string()
                        title=move || if terminal.get() { "Back to the chat" } else { "A shell in this session's worktree" }
                        on:click=move |_| terminal.update(|shown| *shown = !*shown)
                    >
                        {move || if terminal.get() { "Chat" } else { "Terminal" }}
                    </button>
                </Show>
                <button
                    class="icon-button"
                    class:active=move || ui.find.with(Option::is_some)
                    title="Find in transcript"
                    aria-label="Find in transcript"
                    data-action="find"
                    on:click=move |_| ui.find.update(|find| *find = match find {
                        Some(_) => None,
                        None => Some(String::new()),
                    })
                >
                    <span aria-hidden="true">"⌕"</span>
                </button>
                <button
                    class="icon-button"
                    class:active=move || ui.inspector.with(Option::is_some)
                    title="Inspector"
                    aria-label="Inspector"
                    data-action="inspector"
                    on:click=toggle_inspector
                >
                    <span aria-hidden="true">"ⓘ"</span>
                </button>
                <div class="menu-anchor">
                    <button
                        class="icon-button"
                        title="More"
                        aria-label="More"
                        aria-expanded=move || more.get().to_string()
                        data-action="more"
                        on:click=move |_| more.update(|open| *open = !*open)
                    >
                        <span aria-hidden="true">"⋯"</span>
                    </button>
                    <Show when=move || more.get()>
                        <div class="menu" role="menu">
                            <button
                                role="menuitem"
                                data-action="link-pr"
                                on:click=move |_| {
                                    more.set(false);
                                    ui.link_pr.set(true);
                                }
                            >
                                "Link a pull request…"
                            </button>
                        </div>
                    </Show>
                </div>
            </div>
        </header>
    }
}

/// The transcript: the window of entries, then what streams now, following the end while it
/// is scrolled there.
#[component]
fn Transcript(here: Here, comment: Callback<String>) -> impl IntoView {
    let live = here.live;
    let scroll = here.ui.scroll;
    let scroller = NodeRef::<leptos::html::Div>::new();
    let following = live.following;
    // After the page changes, a transcript that followed the end shows the end again.
    Effect::new(move |_| {
        live.len.track();
        live.streaming.track();
        live.questions.track();
        if following.get_untracked() {
            request_animation_frame(move || {
                // The view may be gone by the next frame.
                if let Some(el) = scroller.try_get_untracked().flatten() {
                    el.set_scroll_top(el.scroll_height());
                }
            });
        }
    });
    let on_scroll = move |_| {
        if let Some(el) = scroller.get_untracked() {
            scroll.set(el.scroll_top());
            let at_end = el.scroll_height() - el.scroll_top() - el.client_height() < 48;
            if following.get_untracked() != at_end {
                following.set(at_end);
            }
        }
    };
    let earlier = move || live.start.get() > 0;
    view! {
        <PassageComment root=scroller comment=comment />
        <div class="transcript" node_ref=scroller on:scroll=on_scroll>
            <div class="transcript-column">
                <Show when=earlier>
                    <button
                        class="link show-earlier"
                        on:click=move |_| live.start.update(|start| *start = start.saturating_sub(WINDOW))
                    >
                        "Show earlier messages"
                    </button>
                </Show>
                <Show when=move || !live.head.with(|head| head.loaded)>
                    <p class="status"><span class="spinner" aria-hidden="true"></span>"Loading the transcript…"</p>
                </Show>
                <For each=move || live.start.get()..live.len.get() key=|at| *at let:at>
                    <EntryRow here=here at=at />
                </For>
                <Streaming live=live />
            </div>
        </div>
    }
}

/// The entry at `at`.
#[component]
fn EntryRow(here: Here, at: usize) -> impl IntoView {
    let live = here.live;
    let Some(entry) = live
        .session
        .with_value(|session| session.entries.get(at).cloned())
    else {
        return ().into_any();
    };
    let notice = |text: String, attention: bool| {
        view! { <div class="entry notice" class:attention=attention data-entry=at>{text}</div> }
            .into_any()
    };
    match entry {
        // A sub-agent's own items show on its page.
        Entry::Item(item) if transcript::nested(&item) => ().into_any(),
        Entry::Item(item) => match item.body {
            ItemBody::UserMessage { text, attachments } => {
                let images = (!attachments.is_empty())
                    .then(|| view! { <MessageImages here=here attachments=attachments /> });
                view! {
                    <div class="entry user" data-entry=at>
                        {images}
                        <div class="bubble"><span class="bubble-text">{text}</span></div>
                    </div>
                }
                .into_any()
            }
            ItemBody::AssistantMessage { text } => view! {
                <div class="entry assistant markdown" data-entry=at inner_html=markdown::html(&text)></div>
            }
            .into_any(),
            ItemBody::Reasoning { text } => view! {
                <details class="entry reasoning" data-entry=at>
                    <summary>{first_line(&text).to_owned()}</summary>
                    <p>{text.clone()}</p>
                </details>
            }
            .into_any(),
            ItemBody::ToolCall { name, .. } if transcript::runs_agent(&name) => {
                view! { <SubAgentCard here=here at=at call=item.id.clone() /> }.into_any()
            }
            ItemBody::ToolCall { name, input } => {
                let tool = live.tool(&item.id);
                view! { <ToolRow at=at name=name summary=tool_summary(&input) tool=tool /> }.into_any()
            }
            // Shown in its call's row.
            ItemBody::ToolResult { .. } | ItemBody::Unknown => ().into_any(),
        },
        Entry::Notice { text, attention } => notice(text, attention),
        Entry::Switch(text) => notice(text, false),
        Entry::Resolved { text, .. } => notice(text, false),
        Entry::TurnEnded {
            took,
            interrupted,
            account,
            model,
        } => {
            let mut parts = Vec::new();
            if interrupted {
                parts.push("Interrupted".to_owned());
            }
            parts.extend(took.map(duration));
            parts.extend([account, model].into_iter().filter(|part| !part.is_empty()));
            view! { <div class="entry turn-end secondary-text" data-entry=at>{parts.join(" · ")}</div> }
                .into_any()
        }
        Entry::TurnFailed { .. } => view! { <FailureCard here=here at=at /> }.into_any(),
        Entry::Child { .. } => {
            // The person's agent starts helpers, each a card of its own.
            let helpers = here
                .own()
                .with_untracked(|own| own.as_ref().is_some_and(|own| own.personal_agent.is_some()));
            if helpers {
                view! { <HelperCards here=here at=at /> }.into_any()
            } else {
                view! { <ChildrenCard here=here at=at /> }.into_any()
            }
        }
        Entry::Report { .. } => view! { <AgentsReported here=here at=at /> }.into_any(),
        Entry::Pr(number) => {
            let url = live.session.with_value(|session| {
                session.prs.iter().find(|pr| pr.number == number).map(|pr| pr.url.clone())
            });
            match url {
                Some(url) => view! {
                    <div class="entry notice" data-entry=at>
                        "Linked "
                        <a href=url target="_blank" rel="noopener">{format!("pull request #{number}")}</a>
                    </div>
                }
                .into_any(),
                None => notice(format!("Linked pull request #{number}"), false),
            }
        }
        Entry::Artifact(artifact) => {
            view! { <ArtifactCard here=here at=at artifact=artifact /> }.into_any()
        }
    }
}

/// A tool call as one quiet row; opened, its output.
#[component]
fn ToolRow(at: usize, name: String, summary: String, tool: ArcRwSignal<Tool>) -> impl IntoView {
    let state = {
        let tool = tool.clone();
        move || {
            tool.with(|tool| match (&tool.approval, &tool.result) {
                (_, Some((_, true))) | (Some(ToolApproval::Denied), _) => "failed",
                (_, Some(_)) => "done",
                (Some(ToolApproval::Pending), None) => "needs-you",
                _ => "running",
            })
        }
    };
    let output = move || {
        tool.with(|tool| tool.result.clone()).map(|(output, _)| {
            view! { <pre class="tool-output">{output}</pre> }
        })
    };
    view! {
        <details class="entry tool" data-entry=at>
            <summary>
                <span class=move || format!("tool-state {}", state()) aria-hidden="true"></span>
                <span class="tool-name">{name}</span>
                <span class="tool-summary mono">{summary}</span>
            </summary>
            {output}
        </details>
    }
}

/// What streams now, after the entries; while a turn runs with nothing streaming, that it
/// works.
#[component]
fn Streaming(live: Live) -> impl IntoView {
    move || {
        let items = live.streaming.get();
        let working = items.is_empty() && live.head.with(|head| head.running);
        let rows = items
            .into_iter()
            .map(|item| match item.body {
                ItemBody::AssistantMessage { text } => view! {
                    <div class="entry assistant markdown streaming" inner_html=markdown::html(&text)></div>
                }
                .into_any(),
                ItemBody::Reasoning { text } => view! {
                    <div class="entry reasoning streaming">{first_line(&text).to_owned()}</div>
                }
                .into_any(),
                ItemBody::ToolCall { name, input } => view! {
                    <div class="entry tool streaming">
                        <span class="tool-state running" aria-hidden="true"></span>
                        <span class="tool-name">{name}</span>
                        <span class="tool-summary mono">{tool_summary(&input)}</span>
                    </div>
                }
                .into_any(),
                _ => ().into_any(),
            })
            .collect_view();
        view! {
            {rows}
            {working.then(|| view! {
                <p class="status working"><span class="spinner" aria-hidden="true"></span>"Working…"</p>
            })}
        }
    }
}

/// The request pinned above the composer (`RequestCard`): the oldest approval, else the
/// oldest question, with "+N more" while others wait.
// screen: request-card
#[component]
fn RequestCard(here: Here) -> impl IntoView {
    let (live, send) = (here.live, here.send);
    let session_id = here.session_id.get_value();
    move || {
        let approvals = live.approvals.get();
        let questions = live.questions.get();
        let more = (approvals.len() + questions.len()).saturating_sub(1);
        if let Some(approval) = approvals.into_iter().next() {
            if approval.secret_request.is_some() {
                return view! { <SecretRequestCard here=here approval=approval more=more /> }
                    .into_any();
            }
            if approval.secret.is_some() {
                return view! { <SecretStoreAsk here=here approval=approval more=more /> }
                    .into_any();
            }
            return view! { <ApprovalCard approval=approval session_id=session_id.clone() send=send more=more /> }
                .into_any();
        }
        if let Some(question) = questions.into_iter().next() {
            return view! { <QuestionCard question=question session_id=session_id.clone() send=send more=more /> }
                .into_any();
        }
        ().into_any()
    }
}

/// Why a request is put to whom: the primary session first, or the person and why.
pub(crate) fn why(
    routed_to: Route,
    reason: Option<herder_protocol::EscalationReason>,
    note: Option<&str>,
) -> Vec<String> {
    let mut lines = Vec::new();
    match (routed_to, reason) {
        (Route::Primary, _) => {
            lines.push("Asked of the primary session first; you can answer it.".to_owned())
        }
        (_, Some(reason)) => lines.push(format!("Escalated to you: {}.", reason_text(reason))),
        _ => {}
    }
    lines.extend(note.map(|note| format!("“{note}”")));
    lines
}

#[component]
fn ApprovalCard(
    approval: PendingApproval,
    session_id: SessionId,
    send: Callback<CommandBody>,
    more: usize,
) -> impl IntoView {
    let more = (more > 0).then(
        || view! { <span class="request-more secondary-text">{format!("+{more} more")}</span> },
    );
    let id = approval.id.clone();
    let answer = move |decision| {
        let (session_id, approval_id) = (session_id.clone(), id.clone());
        move |_| {
            send.run(CommandBody::AnswerApproval {
                session_id: session_id.clone(),
                approval_id: approval_id.clone(),
                decision,
            });
        }
    };
    let why = why(
        approval.routed_to,
        approval.reason,
        approval.note.as_deref(),
    )
    .into_iter()
    .map(|line| view! { <p class="request-why secondary-text">{line}</p> })
    .collect_view();
    view! {
        <section class="request-card approval" data-approval=approval.id.to_string() aria-label="Approval">
            <header class="request-head">
                <span class="request-kind">"Approval"</span>
                {more}
            </header>
            <p class="request-text">{approval.summary.clone()}</p>
            {why}
            <div class="request-actions">
                <button class="secondary big" data-action="deny" on:click=answer(ApprovalDecision::Deny)>"Deny"</button>
                <button class="primary big" data-action="allow" on:click=answer(ApprovalDecision::Allow)>"Allow"</button>
            </div>
        </section>
    }
}

#[component]
fn QuestionCard(
    question: PendingQuestion,
    session_id: SessionId,
    send: Callback<CommandBody>,
    more: usize,
) -> impl IntoView {
    let more = (more > 0).then(
        || view! { <span class="request-more secondary-text">{format!("+{more} more")}</span> },
    );
    let picked = RwSignal::new(Vec::<u32>::new());
    let answer = {
        let (session_id, question_id) = (session_id.clone(), question.id.clone());
        move |answer: Answer| {
            send.run(CommandBody::AnswerQuestion {
                session_id: session_id.clone(),
                question_id: question_id.clone(),
                answer,
                images: Vec::new(),
                files: Vec::new(),
            });
        }
    };
    let multi = question.multi_select;
    let choices = question
        .choices
        .iter()
        .enumerate()
        .map(|(at, choice)| {
            let index = u32::try_from(at).unwrap_or(u32::MAX);
            let answer = answer.clone();
            let on_click = move |_| {
                if multi {
                    picked.update(|picked| match picked.iter().position(|&p| p == index) {
                        Some(found) => drop(picked.remove(found)),
                        None => picked.push(index),
                    });
                } else {
                    answer(Answer::Choice { index });
                }
            };
            view! {
                <button
                    class="choice"
                    class:picked=move || picked.with(|picked| picked.contains(&index))
                    data-choice=at
                    on:click=on_click
                >
                    <span class="choice-number">{at + 1}</span>
                    <span class="choice-text">{choice.clone()}</span>
                </button>
            }
        })
        .collect_view();
    let send_picked = multi.then(|| {
        view! {
            <button
                class="primary big"
                data-action="answer"
                prop:disabled=move || picked.with(Vec::is_empty)
                on:click=move |_| answer(Answer::Choices { indices: picked.get_untracked() })
            >
                "Answer"
            </button>
        }
    });
    let free = question.choices.is_empty();
    let why = why(
        question.routed_to,
        question.reason,
        question.note.as_deref(),
    )
    .into_iter()
    .map(|line| view! { <p class="request-why secondary-text">{line}</p> })
    .collect_view();
    view! {
        <section class="request-card question" data-question=question.id.to_string() aria-label="Question">
            <header class="request-head">
                <span class="request-kind">"Question"</span>
                {more}
            </header>
            <div class="request-text markdown" inner_html=markdown::html(&question.text)></div>
            {why}
            <div class="choices">{choices}</div>
            {send_picked}
            <p class="request-why secondary-text">
                {if free { "Type your answer below." } else { "Or type an answer below." }}
            </p>
        </section>
    }
}

/// The session's composer: it sends a prompt, or answers the question waiting on the person
/// with the text typed; stop interrupts the turn.
#[component]
fn SessionComposer(
    ctx: Ctx,
    live: Live,
    opened: Opened,
    machine: Memo<Option<(String, Vec<Account>)>>,
    error: RwSignal<Option<String>>,
    send: Callback<CommandBody>,
    comment: RwSignal<Option<String>>,
) -> impl IntoView {
    let text = RwSignal::new(String::new());
    // A passage commented on goes at the top of what the person is writing.
    Effect::new(move |_| {
        if let Some(quoted) = comment.get() {
            comment.set(None);
            text.update(|text| {
                *text = if text.is_empty() {
                    quoted
                } else {
                    format!("{quoted}\n\n{text}")
                };
            });
        }
    });
    let images = RwSignal::new(Vec::<Attached>::new());
    let sending = RwSignal::new(false);
    let session_id = opened.session_id.clone();
    let question = move || live.questions.with(|questions| questions.first().cloned());
    let skills = {
        let (via, session_id) = (opened.via.clone(), session_id.clone());
        Signal::derive(move || {
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .find(|m| m.host_id == via)
                    .map(|m| crate::starting::of_session(m, &session_id))
                    .unwrap_or_default()
            })
        })
    };
    let client = ctx.client.clone();
    let via = opened.via.clone();
    let submit = {
        let session_id = session_id.clone();
        Callback::new(move |()| {
            let prompt = text.get_untracked();
            let attached = images.get_untracked();
            let command = match question() {
                Some(question) if attached.is_empty() => CommandBody::AnswerQuestion {
                    session_id: session_id.clone(),
                    question_id: question.id,
                    answer: Answer::Text {
                        text: prompt.clone(),
                    },
                    images: Vec::new(),
                    files: Vec::new(),
                },
                _ => CommandBody::SendPrompt {
                    session_id: session_id.clone(),
                    text: prompt.clone(),
                    images: attached.iter().map(|a| a.image.clone()).collect(),
                    files: Vec::new(),
                },
            };
            text.set(String::new());
            images.set(Vec::new());
            error.set(None);
            sending.set(true);
            live.following.set(true);
            let (client, via) = (client.clone(), via.clone());
            spawn_local(async move {
                if let Err(err) = client.send(via, command).await {
                    // Nothing went: the prompt comes back, with why.
                    text.set(prompt);
                    images.set(attached);
                    error.set(Some(err.to_string()));
                }
                sending.set(false);
            });
        })
    };
    let stop = {
        let session_id = session_id.clone();
        Callback::new(move |()| {
            send.run(CommandBody::Interrupt {
                session_id: session_id.clone(),
            });
        })
    };
    let read_only = move || live.head.with(|head| head.status == SessionStatus::Moved);
    let placeholder = Signal::derive(move || {
        if read_only() {
            "This session moved to another machine.".to_owned()
        } else if question().is_some() {
            "Answer, or send a message".to_owned()
        } else {
            "Message".to_owned()
        }
    });
    let accounts = Signal::derive(move || {
        machine.with(|m| m.as_ref().map(|m| m.1.clone()).unwrap_or_default())
    });
    let pick_account = {
        let session_id = session_id.clone();
        Callback::new(move |account: Account| {
            let same = live
                .head
                .with_untracked(|head| head.provider.as_ref() == Some(&account.provider));
            send.run(if same {
                CommandBody::SwitchAccount {
                    session_id: session_id.clone(),
                    account_id: account.account_id,
                }
            } else {
                CommandBody::SwitchProvider {
                    session_id: session_id.clone(),
                    account_id: account.account_id,
                    model: None,
                }
            });
        })
    };
    let pick_model = {
        let session_id = session_id.clone();
        Callback::new(move |model: String| {
            if !model.is_empty() && live.head.with_untracked(|head| head.model != model) {
                send.run(CommandBody::SetModel {
                    session_id: session_id.clone(),
                    model,
                });
            }
        })
    };
    let pick_mode = Callback::new(move |mode: PermissionMode| {
        send.run(CommandBody::SetPermissionMode {
            session_id: session_id.clone(),
            mode,
        });
    });
    view! {
        <Composer
            text=text
            images=images
            error=error
            running=Signal::derive(move || live.head.with(|head| head.running))
            disabled=Signal::derive(move || sending.get() || read_only())
            placeholder=placeholder
            send=submit
            stop=stop
            skills=skills
        >
            <ModelPicker
                accounts=accounts
                account=Signal::derive(move || live.head.with(|head| head.account_id.clone()))
                model=Signal::derive(move || live.head.with(|head| head.model.clone()))
                mode=Signal::derive(move || live.head.with(|head| head.mode))
                pick_account=pick_account
                pick_model=pick_model
                pick_mode=pick_mode
            />
        </Composer>
    }
}
