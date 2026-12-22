//! The open session's transcript, as OpenCode draws a chat.
//!
//! - The user's message: a bar in the accent, on the panel background.
//! - The agent's text: Markdown, three columns in, no frame; a reply ends with a footer,
//!   `▣ account · model · 1m 12s`.
//! - Reasoning: one line, `+ Thought: <first line> · 4s`.
//! - A tool call: one dense line, `→ Read src/api.rs`, which grows into a block on the panel
//!   when it has output or a diff ([`super::tools`]).
//! - Switches: a rule across the pane. Failures: a block with the bar in `error`.
//!
//! Items the item cursor (`[` / `]`) reaches are marked in the margin while the transcript
//! has the keys; `e` or a tap expands one. Rows are built here, wrapped to the pane, so the
//! pane knows how many there are to scroll.

use std::collections::{HashMap, HashSet};

use herder_protocol::{
    Attachment, AttachmentId, ErrorClass, HostId, Item, ItemBody, ItemId, SessionId,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use super::markdown::{self, wrap, wrap_joined};
use super::tools;
use crate::action::Action;
use crate::app::{App, Focus, Latest};
use crate::chat::{Chat, ChatAct};
use crate::mouse::{Click, Hits, Wheel};
use crate::session::{Delivery, Entry, Session, SessionKey, Tone, first_line};
use crate::ui::Tone as Meaning;
use crate::ui::glyphs::Glyphs;
use crate::ui::theme::Theme;
use crate::ui::{Ui, badge, fill, fit, spread};

/// Columns the agent's text and one-line items start in.
pub(super) const INDENT: usize = 3;

/// Screens at least this wide split diffs into two columns, as OpenCode's.
const SPLIT: u16 = 120;

/// One row of the transcript.
pub(crate) struct Row {
    pub line: Line<'static>,
    /// Backgrounds under the line: from which column, how many (0 to the end), what style.
    pub fills: Vec<(u16, u16, Style)>,
    /// The item the row belongs to, by index into the items drawn.
    pub item: Option<usize>,
    /// The column the row's text starts in, past bars and indents: a selection copies from
    /// there ([`crate::selection`]).
    pub text: u16,
    /// How the row's text follows the row before it, when copied.
    pub join: Join,
}

/// How a row's text follows the row before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Join {
    /// On a line of its own.
    #[default]
    Line,
    /// The same line, wrapped at a space.
    Space,
    /// The same line, wrapped inside a word.
    Glued,
}

impl Row {
    pub(super) fn new(line: Line<'static>) -> Self {
        Self::text(line, 0, Join::Line)
    }

    /// A row whose text starts in column `text`, following the row before as `join` says.
    pub(super) fn text(line: Line<'static>, text: usize, join: Join) -> Self {
        Self {
            line,
            fills: Vec::new(),
            item: None,
            text: u16::try_from(text).unwrap_or(u16::MAX),
            join,
        }
    }

    /// A row of a block on the panel, behind a bar of `bar`'s colour.
    pub(super) fn panel(ui: Ui, bar: ratatui::style::Color, rest: Vec<Span<'static>>) -> Self {
        Self::panel_joined(ui, bar, rest, Join::Line)
    }

    /// [`Row::panel`], following the row before as `join` says.
    pub(super) fn panel_joined(
        ui: Ui,
        bar: ratatui::style::Color,
        rest: Vec<Span<'static>>,
        join: Join,
    ) -> Self {
        let mut spans = vec![
            Span::styled(ui.glyphs.bar, Style::new().fg(bar)),
            Span::raw(" "),
        ];
        spans.extend(rest);
        let text = crate::ui::width(ui.glyphs.bar) + 1;
        let mut row = Self::text(Line::from(spans), text, join);
        row.fills.push((0, 0, ui.panel()));
        row
    }
}

/// Builds the transcript's rows.
pub(super) struct Builder<'a> {
    pub ui: Ui<'a>,
    /// Columns the rows take.
    pub width: usize,
    /// Blocks get a blank row above and below, as on a desktop.
    pub padded: bool,
    /// Diffs are split into two columns.
    pub split: bool,
    pub chat: &'a Chat,
    /// The machine the session runs on, and those it was forked from, by name.
    pub machine: String,
    pub machines: HashMap<&'a HostId, String>,
    pub session: &'a Session,
    /// The open session's worktree, which paths are shown relative to.
    pub worktree: &'a str,
    /// Each tool call's result: its output, and whether it failed.
    pub results: HashMap<&'a ItemId, (&'a str, bool)>,
    /// Each tool call's first result in the transcript, by its id.
    pub result_ids: HashMap<&'a ItemId, &'a ItemId>,
    /// The items of the transcript, by id, with the item before each: built once, so
    /// nothing looks one up by scanning the transcript.
    pub previous: HashMap<&'a ItemId, Option<&'a ItemId>>,
    /// The session's listed children.
    pub children: HashMap<&'a SessionId, &'a Session>,
    /// When the session is the person's agent, its helpers: each one's number and summary.
    pub helpers: HashMap<SessionId, (usize, Option<String>)>,
    /// `account` and `model`, for a reply's footer.
    pub footer: (String, String),
    pub rows: Vec<Row>,
    /// The items the cursor reaches, in order.
    pub items: Vec<ItemId>,
    /// The item the rows being added belong to.
    item: Option<usize>,
    /// Whether the last thing added was a block, which a blank row sets off.
    last_block: bool,
}

impl<'a> Builder<'a> {
    /// Starts a new thing: one line (`block` false) or a block. A blank row sets blocks off
    /// from what is around them; one-line things run together.
    pub fn start(&mut self, block: bool) {
        if !self.rows.is_empty() && (block || self.last_block) {
            self.rows.push(Row::new(Line::raw("")));
        }
        self.last_block = block;
        self.item = None;
    }

    /// The rows added from now on belong to the item `id`, which the cursor can reach.
    pub fn select(&mut self, id: &ItemId) {
        self.item = Some(self.items.len());
        self.items.push(id.clone());
    }

    pub fn push(&mut self, mut row: Row) {
        row.item = self.item;
        self.rows.push(row);
    }

    /// A one-line thing, its text past the indent.
    pub fn line(&mut self, line: Line<'static>) {
        self.push(Row::text(line, INDENT, Join::Line));
    }

    /// Whether `id` is expanded.
    pub fn expanded(&self, id: &ItemId) -> bool {
        self.chat.expanded.contains(id)
    }

    /// The indent of a one-line item.
    pub fn indent() -> Span<'static> {
        Span::raw(" ".repeat(INDENT))
    }

    fn entry(&mut self, entry: &'a Entry) {
        let ui = self.ui;
        let theme = ui.theme;
        match entry {
            Entry::Item(item) => self.item(item, false),
            Entry::Notice { text, tone } => {
                let style = match tone {
                    Tone::Info => ui.muted(),
                    Tone::Attention => Style::new().fg(theme.attention),
                };
                self.start(false);
                self.one_line(
                    vec![Span::styled(
                        ui.glyphs.states[8],
                        style.add_modifier(Modifier::BOLD),
                    )],
                    text,
                    style,
                );
            }
            Entry::Resolved { approval, text } => {
                let mark = if *approval {
                    ui.glyphs.approval
                } else {
                    ui.glyphs.question
                };
                self.start(false);
                self.one_line(vec![Span::styled(mark, ui.muted())], text, ui.muted());
            }
            Entry::TurnEnded { took, interrupted } => {
                let (account, model) = self.footer.clone();
                let mut parts = vec![Span::styled(account, ui.text())];
                if !model.is_empty() {
                    parts.push(Span::styled(model, ui.muted()));
                }
                if let Some(took) = took {
                    parts.push(Span::styled(duration(*took), ui.muted()));
                }
                if *interrupted {
                    parts.push(Span::styled("interrupted", ui.tone(Meaning::Warning)));
                }
                let mut spans = vec![
                    Self::indent(),
                    Span::styled(ui.glyphs.reply, ui.accent()),
                    Span::raw(" "),
                ];
                spans.extend(ui.joined(parts));
                self.start(true);
                self.line(fit(Line::from(spans), self.width, ui.glyphs));
            }
            Entry::TurnFailed { class, message } => {
                let class = match class {
                    ErrorClass::LimitReached => "limit reached",
                    ErrorClass::Auth => "login needed",
                    ErrorClass::Unreachable => "endpoint unreachable",
                    ErrorClass::Transient => "transient",
                    ErrorClass::Fatal => "fatal",
                };
                self.start(true);
                let title = vec![
                    Span::styled(
                        ui.glyphs.state(crate::ui::state::State::Error),
                        ui.failure(),
                    ),
                    Span::raw(" "),
                    Span::styled("turn failed", ui.strong()),
                    Span::styled(format!("{}{class}", ui.glyphs.separator), ui.muted()),
                ];
                let body: Vec<Line<'static>> = message
                    .lines()
                    .flat_map(|line| {
                        wrap(
                            &[(line.to_owned(), ui.text())],
                            self.width.saturating_sub(3).max(1),
                            &[],
                            &[],
                        )
                    })
                    .collect();
                self.block(theme.error, title, body);
            }
            Entry::Switch(text) => self.rule(text),
            Entry::Forked { from_host } => {
                let from = self.machines.get(from_host).map_or("", String::as_str);
                self.rule(&format!("switched to {} (from {from})", self.machine));
            }
            Entry::Child { session_id, task } if self.helpers.contains_key(session_id) => {
                self.helper_card(session_id, task);
            }
            Entry::Child { session_id, task } => {
                self.start(false);
                let child = self.children.get(session_id).copied();
                let mut spans = vec![
                    Self::indent(),
                    Span::styled(ui.glyphs.tools[6], ui.muted()),
                    Span::raw(" "),
                    Span::styled("Task", ui.text()),
                    Span::raw(" "),
                    Span::styled(task.clone(), ui.muted()),
                ];
                if let Some(child) = child.filter(|child| !child.branch.is_empty()) {
                    spans.push(Span::styled(
                        format!(" {} ", ui.glyphs.states[7]),
                        ui.muted(),
                    ));
                    spans.push(Span::styled(child.branch.clone(), ui.muted()));
                }
                self.line(fit(Line::from(spans), self.width, ui.glyphs));
                if let Some(child) = child {
                    let now = tools::child_now(ui, child);
                    let mut spans = vec![
                        Span::raw(" ".repeat(INDENT + 2)),
                        Span::styled(format!("{} ", ui.glyphs.last), ui.muted()),
                    ];
                    spans.extend(now);
                    self.line(fit(Line::from(spans), self.width, ui.glyphs));
                }
            }
            Entry::Report {
                session_id,
                summary,
            } => {
                self.start(false);
                let task = self
                    .children
                    .get(session_id)
                    .map_or_else(|| session_id.to_string(), |child| child.title());
                let text = format!("report from {task}: {}", first_line(summary));
                self.one_line(
                    vec![Span::styled(ui.glyphs.last, ui.muted())],
                    &text,
                    ui.muted(),
                );
            }
            Entry::Pr(number) => {
                self.start(false);
                let pr = self.session.prs.iter().find(|pr| pr.number == *number);
                let mut spans = vec![
                    Self::indent(),
                    Span::styled(ui.glyphs.pr, ui.muted()),
                    Span::raw(" "),
                    Span::styled(format!("#{number}"), ui.text()),
                ];
                if let Some(pr) = pr {
                    spans.push(Span::raw(" "));
                    spans.push(Span::styled(pr.title.clone(), ui.muted()));
                    spans.push(Span::styled(ui.glyphs.separator, ui.muted()));
                    spans.extend(tools::pr_state(ui, pr));
                }
                self.line(fit(Line::from(spans), self.width, ui.glyphs));
            }
        }
    }

    /// A helper card in the person's agent's transcript: the helper's number and title, what
    /// it is doing, its summary, and the commands that open and promote it.
    fn helper_card(&mut self, session_id: &SessionId, task: &str) {
        let ui = self.ui;
        let Some((n, summary)) = self.helpers.get(session_id).cloned() else {
            return;
        };
        let child = self.children.get(session_id).copied();
        let title = child.map_or_else(|| task.to_owned(), Session::title);
        self.start(true);
        let mut body = Vec::new();
        // What it is doing while it works or waits on the person.
        if let Some(child) = child.filter(|child| child.turn.is_some() || child.needs_user()) {
            body.push(Line::from(tools::child_now(ui, child)));
        }
        if let Some(summary) = summary {
            body.push(Line::from(Span::styled(summary, ui.muted())));
        }
        body.push(Line::from(Span::styled(
            format!(
                "/helper {n} opens it {} /promote {n} makes it a session",
                ui.glyphs.separator.trim()
            ),
            ui.accent(),
        )));
        let title = vec![
            Span::styled(format!("helper {n}"), ui.strong()),
            Span::styled(ui.glyphs.separator, ui.muted()),
            Span::styled(title, ui.text()),
        ];
        self.block(ui.theme.border, title, body);
    }

    /// A one-line item: `mark`, then `text` in `style`, cut to the pane.
    fn one_line(&mut self, mark: Vec<Span<'static>>, text: &str, style: Style) {
        let mut spans = vec![Self::indent()];
        spans.extend(mark);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(first_line(text).to_owned(), style));
        let line = fit(Line::from(spans), self.width, self.ui.glyphs);
        self.line(line);
    }

    /// A centred line across the pane, as for a switch.
    fn rule(&mut self, text: &str) {
        let (ui, theme) = (self.ui, self.ui.theme);
        self.start(true);
        let label = format!(" {text} ");
        let room = self.width.saturating_sub(crate::ui::width(&label));
        let left = room / 2;
        let rule = Style::new().fg(theme.border_subtle);
        let line = Line::from(vec![
            Span::styled("─".repeat(left), rule),
            Span::styled(label, ui.muted()),
            Span::styled("─".repeat(room - left), rule),
        ]);
        self.push(Row::new(fit(line, self.width, ui.glyphs)));
    }

    /// A block: a bar of `bar`'s colour down the left on the panel, `title`, then `body`.
    pub fn block(
        &mut self,
        bar: ratatui::style::Color,
        title: Vec<Span<'static>>,
        body: Vec<Line<'static>>,
    ) {
        let ui = self.ui;
        let room = self.width.saturating_sub(3);
        if self.padded {
            self.push(Row::panel(ui, bar, vec![]));
        }
        let title = fit(Line::from(title), room, ui.glyphs);
        self.push(Row::panel(ui, bar, title.spans));
        for line in body {
            self.push(Row::panel(ui, bar, line.spans));
        }
        if self.padded {
            self.push(Row::panel(ui, bar, vec![]));
        }
    }

    fn item(&mut self, item: &'a Item, streaming: bool) {
        // Provider-native child transcripts belong under their spawning tool, not in the main chat.
        if item.parent_call_id.is_some() {
            return;
        }
        let ui = self.ui;
        match &item.body {
            ItemBody::UserMessage { text, attachments } => {
                let from = if item.follow_up.is_some() {
                    From::Herder
                } else {
                    From::User
                };
                self.user(Some(&item.id), text, attachments, from);
            }
            ItemBody::AssistantMessage { text } => {
                self.start(true);
                self.select(&item.id);
                let text = tools::clean(text);
                for row in markdown::markdown(ui, &text, INDENT, self.width.saturating_sub(1)) {
                    self.push(row);
                }
            }
            ItemBody::Reasoning { text } => {
                if !self.chat.thinking {
                    return;
                }
                self.start(false);
                self.select(&item.id);
                let took = self.took(&item.id);
                let label = if streaming { "Thinking:" } else { "Thought:" };
                let thought = ui.secondary();
                let mut spans = vec![
                    Self::indent(),
                    Span::styled(format!("+ {label} "), thought),
                    Span::styled(first_line(text).to_owned(), ui.muted()),
                ];
                if let Some(took) = took {
                    spans.push(Span::styled(
                        format!("{}{}", ui.glyphs.separator, duration(took)),
                        ui.muted(),
                    ));
                }
                self.line(fit(Line::from(spans), self.width, ui.glyphs));
                if self.expanded(&item.id) {
                    let style = ui.muted().add_modifier(Modifier::ITALIC);
                    let pad = vec![Span::raw(" ".repeat(INDENT + 2))];
                    let text = tools::clean(text);
                    for line in text.lines().skip_while(|line| line.trim().is_empty()) {
                        let runs = [(line.to_owned(), style)];
                        for (line, join) in wrap_joined(&runs, self.width - 1, &pad, &pad) {
                            self.push(Row::text(line, INDENT + 2, join));
                        }
                    }
                }
            }
            ItemBody::ToolCall { name, input } => {
                let result = self.results.get(&item.id).copied();
                tools::tool(self, item, name, input, result);
            }
            ItemBody::ToolResult {
                call_id,
                output,
                is_error,
            } => {
                // Shown with its call; a result whose call is not in the transcript shows
                // on its own.
                if !self.previous.contains_key(call_id) {
                    tools::orphan(self, item, output, *is_error);
                }
            }
            ItemBody::Unknown => {}
        }
        if streaming && let Some(last) = self.rows.last_mut() {
            last.line
                .push_span(Span::styled(ui.glyphs.cursor, ui.accent()));
        }
    }

    /// A prompt: a bar in the accent, the text on the panel; badged while it is on its way or
    /// the daemon holds it behind a running turn, or as from herder, with a muted bar, when
    /// herder sent it. A refused one has a bar in the error colour and says why under it.
    fn user(&mut self, id: Option<&ItemId>, text: &str, images: &[Attachment], from: From<'_>) {
        let ui = self.ui;
        self.start(true);
        if let Some(id) = id {
            self.select(id);
        }
        let bar = match from {
            From::Herder => ui.theme.border,
            From::Failed(_) => ui.theme.error,
            From::User | From::Sending | From::Queued => ui.theme.primary,
        };
        let room = self.width.saturating_sub(3).max(1);
        if self.padded {
            self.push(Row::panel(ui, bar, vec![]));
        }
        let mut lines: Vec<(Line<'static>, Join)> = tools::clean(text)
            .lines()
            .flat_map(|line| wrap_joined(&[(line.to_owned(), ui.text())], room, &[], &[]))
            .collect();
        let badge = match from {
            From::Queued => Some(badge::subtle(ui, "queued", ui.theme.warning)),
            From::Sending => Some(badge::subtle(ui, "sending", ui.theme.secondary)),
            From::Failed(_) => Some(badge::subtle(ui, "not sent", ui.theme.error)),
            From::Herder => Some(badge::subtle(ui, "herder", ui.theme.secondary)),
            From::User => None,
        };
        if let Some(badge) = badge
            && let Some((first, _)) = lines.first_mut()
        {
            *first = spread(first.clone(), Line::from(badge), room, ui.glyphs);
        }
        for (line, join) in lines {
            self.push(Row::panel_joined(ui, bar, line.spans, join));
        }
        if let From::Failed(error) = from {
            let error = format!("{} {error}", ui.glyphs.check_fail);
            for line in wrap(&[(error, ui.muted())], room, &[], &[]) {
                self.push(Row::panel(ui, bar, line.spans));
            }
        }
        if !images.is_empty() && !text.is_empty() {
            self.push(Row::panel(ui, bar, vec![]));
        }
        let chips = image_chips(ui, images, &self.session.not_backed_up);
        for row in badge::chip_rows(chips, room) {
            self.push(Row::panel(ui, bar, row.spans));
        }
        if self.padded {
            self.push(Row::panel(ui, bar, vec![]));
        }
    }

    /// Seconds from what came before the item `id` in its turn to the item.
    fn took(&self, id: &ItemId) -> Option<i64> {
        let at = self.session.times.get(id)?;
        let before = self.session.times.get(self.previous.get(id).copied()??)?;
        Some(at.as_second() - before.as_second()).filter(|took| *took > 0)
    }
}

/// Who a prompt in the transcript is from.
#[derive(Clone, Copy)]
enum From<'a> {
    /// A user, or an agent.
    User,
    /// This TUI, on its way to the daemon.
    Sending,
    /// This TUI, waiting behind the running turn.
    Queued,
    /// This TUI, refused: why.
    Failed(&'a str),
    /// herder, following up on its own.
    Herder,
}

/// `seconds` as `4s`, `1m 12s` or `2h 05m`.
pub(super) fn duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// When `key` is the person's agent, its helpers by session: each one's number, as `/helper`
/// and `/promote` take it, and its summary.
fn helpers(app: &App, key: Option<&SessionKey>) -> HashMap<SessionId, (usize, Option<String>)> {
    if key.is_none() || key != app.agent_key().as_ref() {
        return HashMap::new();
    }
    app.helpers()
        .into_iter()
        .enumerate()
        .map(|(at, helper)| {
            let summary = app.head(&helper).and_then(|head| head.summary.clone());
            (helper.session_id, (at + 1, summary))
        })
        .collect()
}

/// The transcript of `session` as rows `width` wide, with the items the cursor reaches.
pub(crate) fn rows(app: &App, session: &Session, width: u16) -> (Vec<Row>, Vec<ItemId>) {
    let ui = app.ui();
    let key = app.open.as_ref();
    let results = session
        .entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Item(item) => Some(item),
            _ => None,
        })
        .chain(&session.streaming)
        .filter_map(|item| match &item.body {
            ItemBody::ToolResult {
                call_id,
                output,
                is_error,
            } => Some((call_id, (output.as_str(), *is_error))),
            _ => None,
        })
        .collect();
    let mut result_ids = HashMap::new();
    let mut previous = HashMap::new();
    let mut last = None;
    for entry in &session.entries {
        if let Entry::Item(item) = entry {
            if let ItemBody::ToolResult { call_id, .. } = &item.body {
                result_ids.entry(call_id).or_insert(&item.id);
            }
            previous.insert(&item.id, last);
            last = Some(&item.id);
        }
    }
    let children = key
        .map(|key| {
            app.children(key)
                .into_iter()
                .filter_map(|child| Some((&child.session_id, app.sessions.get(child)?)))
                .collect()
        })
        .unwrap_or_default();
    let account = key
        .zip(session.account_id.as_ref())
        .map(|(key, id)| {
            crate::account_screen::find(&app.machines, &key.host_id, id)
                .map_or_else(|| id.to_string(), |account| account.label.clone())
        })
        .unwrap_or_default();
    let machines = session
        .entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Forked { from_host } => Some((from_host, app.machine_name(from_host))),
            _ => None,
        })
        .collect();
    let mut builder = Builder {
        ui,
        width: usize::from(width).max(8),
        padded: width >= super::NARROW,
        split: app.width >= SPLIT,
        chat: &app.chat,
        machine: key
            .and_then(|key| app.host_name(key))
            .unwrap_or_else(|| "this machine".to_owned()),
        machines,
        session,
        worktree: &session.worktree,
        results,
        result_ids,
        previous,
        children,
        helpers: helpers(app, key),
        footer: (account, session.model.clone()),
        rows: Vec::new(),
        items: Vec::new(),
        item: None,
        last_block: false,
    };
    for entry in &session.entries {
        builder.entry(entry);
    }
    for item in &session.streaming {
        builder.item(item, true);
    }
    // What this TUI sent, until the daemon's item for it takes its place.
    for sent in &session.outbox {
        let from = match &sent.state {
            Delivery::Failed(error) => From::Failed(error),
            _ if session.turn.is_some() => From::Queued,
            Delivery::Sending => From::Sending,
            Delivery::Delivered => From::User,
        };
        builder.user(None, &sent.text, &[], from);
    }
    (builder.rows, builder.items)
}

/// The open transcript's rows as last built, and what they were built from. Laying out a
/// long transcript (Markdown, wrapping, diffs) costs far more than drawing a screenful of it,
/// so a frame that only scrolls, moves the item cursor or edits the prompt draws from here.
#[derive(Default)]
pub(crate) struct Cache {
    built: Option<Built>,
    pub(crate) rows: Vec<Row>,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("built", &self.built.is_some())
            .field("rows", &self.rows.len())
            .finish()
    }
}

/// Everything the rows depend on: the session and the machines through
/// [`App::revision`], and what keys change without one.
#[derive(PartialEq)]
struct Built {
    session: SessionKey,
    revision: u64,
    width: u16,
    split: bool,
    glyphs: Glyphs,
    theme: Theme,
    expanded: HashSet<ItemId>,
    thinking: bool,
    details: bool,
}

impl Built {
    fn of(app: &App, session: SessionKey, width: u16) -> Self {
        Self {
            session,
            revision: app.revision,
            width,
            split: app.width >= SPLIT,
            glyphs: Glyphs::for_width(app.glyphs, app.width),
            theme: app.theme.clone(),
            expanded: app.chat.expanded.clone(),
            thinking: app.chat.thinking,
            details: app.chat.details,
        }
    }

    /// Whether rows built from `self` are those `app` draws now.
    fn current(&self, app: &App, session: &SessionKey, width: u16) -> bool {
        self.session == *session
            && self.revision == app.revision
            && self.width == width
            && self.split == (app.width >= SPLIT)
            && self.glyphs == Glyphs::for_width(app.glyphs, app.width)
            && self.thinking == app.chat.thinking
            && self.details == app.chat.details
            && self.expanded == app.chat.expanded
            && self.theme == app.theme
    }
}

/// Builds the open transcript's rows `width` wide into `app`'s cache, unless they are there.
fn cached(app: &mut App, key: SessionKey, width: u16) {
    if app
        .transcript
        .built
        .as_ref()
        .is_some_and(|built| built.current(app, &key, width))
    {
        return;
    }
    // By field, not through [`App::shown`]: the selection is reset below.
    let (session, latest) = match app.latest.get(&key) {
        Some(Latest::Shown(latest)) => (&**latest, true),
        _ => match app.sessions.get(&key) {
            Some(session) => (session, false),
            None => return,
        },
    };
    // A selection is kept across rows built again as a turn streams, but not onto another
    // session or width, whose rows are others.
    if app
        .transcript
        .built
        .as_ref()
        .is_none_or(|built| built.session != key || built.width != width)
    {
        app.selection = None;
    }
    let (mut rows, items) = rows(app, session, width);
    if latest {
        let loading = Line::styled("loading earlier messages…", app.ui().muted());
        rows.insert(0, Row::new(loading));
    }
    app.transcript = Cache {
        built: Some(Built::of(app, key, width)),
        rows,
    };
    app.chat.items = items;
}

/// Draws the open session's transcript in `area`, keeping a column of margin each side.
pub(super) fn draw(frame: &mut Frame, area: Rect, app: &mut App, hits: &mut Hits) {
    let theme = app.theme.clone();
    let ui = Ui::new(&theme, Glyphs::for_width(app.glyphs, app.width));
    let Some((key, loaded)) = app
        .open
        .clone()
        .and_then(|key| Some((key.clone(), app.shown(&key)?.0.loaded)))
    else {
        let hint = Line::styled("Select a session and press Enter.", ui.muted());
        frame.render_widget(hint.centered(), super::centered(area, area.width, 1));
        return;
    };
    if area.width < 4 || area.height == 0 {
        return;
    }
    let inner = Rect {
        x: area.x + 1,
        width: area.width - 2,
        ..area
    };
    let loading;
    let rows = if loaded {
        cached(app, key, inner.width);
        &app.transcript.rows[..]
    } else {
        app.chat.items.clear();
        loading = [Row::new(Line::styled("loading…", ui.muted()))];
        &loading[..]
    };
    let cursor = app
        .chat
        .cursor
        .as_ref()
        .and_then(|id| app.chat.items.iter().position(|item| item == id));
    app.scroll.total = rows.len();
    app.scroll.height = usize::from(inner.height);
    // Bring the item under a cursor that just moved into view.
    if std::mem::take(&mut app.chat.reveal)
        && let Some(cursor) = cursor
        && let Some(top) = rows.iter().position(|row| row.item == Some(cursor))
    {
        let first = app.scroll.first_line();
        if top < first || top >= first + app.scroll.height {
            app.scroll.top = Some(top.saturating_sub(1));
            app.scroll.by(0);
        }
    }
    hits.click(area, Click::Open);
    let first = app.scroll.first_line();
    let marked = app.focus == Focus::Transcript;
    let buf = frame.buffer_mut();
    for (y, row) in (inner.y..inner.bottom()).zip(rows.iter().skip(first)) {
        let line_area = Rect::new(inner.x, y, inner.width, 1);
        for &(x, width, style) in &row.fills {
            let x = inner.x + x.min(inner.width);
            let right = if width == 0 {
                inner.right()
            } else {
                (x + width).min(inner.right())
            };
            fill(buf, Rect::new(x, y, right - x, 1), style);
        }
        (&row.line).render(line_area, buf);
        if let Some(item) = row.item {
            if marked && Some(item) == cursor {
                buf[(area.x, y)]
                    .set_symbol(ui.glyphs.cursor)
                    .set_fg(ui.theme.primary);
            }
            hits.click(line_area, Click::Act(Action::Chat(ChatAct::ToggleAt(item))));
        }
    }
    if let Some(selection) = &app.selection {
        crate::selection::highlight(buf, inner, rows, first, selection);
    }
    hits.text = Some(inner);
    hits.wheel(area, Wheel::Transcript);
}

/// A prompt's images and files as chips, `image 1 · 340 KB` and `report.xlsx · 12 KB`. The
/// terminal shows no images: `o` opens them with the desktop's viewer, `w` saves them; the apps
/// fetch and show them inline. Files are for the agent, which read them on the machine.
fn image_chips(
    ui: Ui,
    attachments: &[Attachment],
    not_backed_up: &HashSet<AttachmentId>,
) -> Vec<Span<'static>> {
    let mut images = 0;
    attachments
        .iter()
        .map(|attachment| {
            let (fact, style) = if not_backed_up.contains(&attachment.attachment_id) {
                ("not backed up".to_owned(), ui.muted())
            } else {
                (crate::attach::size(attachment.size), ui.text())
            };
            let label = match &attachment.name {
                Some(name) => name.clone(),
                None => {
                    images += 1;
                    format!("image {images}")
                }
            };
            badge::chip(ui, &format!("{label}{}{fact}", ui.glyphs.separator), style)
        })
        .collect()
}
