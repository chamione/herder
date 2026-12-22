//! The widgets of a session's transcript, as docs/tui-design.md §5.1 draws a chat:
//!
//! - The user's message: on a card, behind a bar in the accent.
//! - The agent's text: Markdown, unframed; a reply ends with a footer,
//!   `▣ account · model · 1m 12s`.
//! - Reasoning: one muted line, `+ Thought: <first line>`, that expands.
//! - A tool call: one row, `→ Read src/api.rs`, with how long it took and how it went; one
//!   with output or a diff expands to it, its first lines and then all of them.
//! - Switches: a rule across the transcript. Failures: a card with the bar in `error`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gtk::pango;
use herder_protocol::{
    CiStatus, ErrorClass, Item, ItemBody, ItemId, PrState, PullRequest, ReviewStatus, SessionHead,
    SessionId, SessionStatus,
};
use serde_json::Value;

use crate::images::Gallery;
use crate::markdown::{self, Block};
use crate::session::{Entry, Session, ToolApproval, duration, first_line};
use crate::tools::{self, Diff, Kind};

/// What drawing an entry needs besides the entry.
pub struct Context<'a> {
    pub session: &'a Session,
    pub bottom: &'a gtk::Stack,
    /// Items expanded by the user, kept across redraws.
    pub expanded: &'a Rc<RefCell<HashSet<ItemId>>>,
    /// Tool calls whose whole output the user asked for.
    pub full: &'a Rc<RefCell<HashSet<ItemId>>>,
    /// Opens a child session, from its task line.
    pub open_child: &'a Rc<dyn Fn(SessionId)>,
    /// The session's images, for its prompts' thumbnails.
    pub gallery: &'a Gallery,
    /// The sessions of its machine, for its children's states.
    pub heads: &'a [SessionHead],
    /// Where the session stands, for a failure's card.
    pub situation: &'a crate::failures::Situation,
    /// What a failure's card, by its entry, asks of the view.
    pub ask_failure: &'a Rc<dyn Fn(usize, crate::failures::Asked)>,
    /// The session's artifacts, for their cards.
    pub artifacts: &'a crate::artifacts::Hooks,
    /// Opens a sub-agent's page, from its card.
    pub open_agent: &'a Rc<dyn Fn(ItemId)>,
    /// Opens the inspector on the session's agents, the child's reports open.
    pub show_agents: &'a Rc<dyn Fn(SessionId)>,
    /// Whether the session is the person's agent, whose children are its helpers, a card
    /// each.
    pub agent: bool,
    /// Makes a helper of the agent a session of its own.
    pub promote: Rc<dyn Fn(SessionId)>,
}

/// What an entry's drawing depends on beyond the entry itself, which never changes: a
/// tool call's result and approval, a pull request's state. An entry is redrawn when this
/// changes.
pub fn signature(session: &Session, entry: &Entry) -> String {
    match entry {
        Entry::Item(Item {
            id,
            body: ItemBody::ToolCall { .. },
            ..
        }) => format!(
            "{:?} {:?} {:?} {:?} {}",
            session
                .result(id)
                .map(|(output, error)| (output.len(), error)),
            session.tool_approval(id),
            session.took(id),
            // A sub-agent's card shows how it stands.
            crate::agents::Agent::find(session, id).map(|agent| (agent.outcome, agent.launched)),
            // Only a call without its result shows whether a turn runs.
            session.result(id).is_none() && session.running()
        ),
        Entry::Pr(number) => format!("{:?}", session.prs.iter().find(|pr| pr.number == *number)),
        _ => String::new(),
    }
}

/// The widget of `entry`; `None` for a tool result drawn with its call.
pub fn entry(cx: &Context, entry: &Entry) -> Option<gtk::Widget> {
    let at = cx
        .session
        .entries
        .iter()
        .position(|known| std::ptr::eq(known, entry));
    let widget: gtk::Widget = match entry {
        // A sub-agent's items show on its page.
        Entry::Item(item) if item.parent_call_id.is_some() => return None,
        Entry::Item(item) => return self::item(cx, item, false),
        Entry::Notice { text, attention } => {
            let label = line_label(text);
            label.add_css_class("notice");
            if *attention {
                label.add_css_class("attention");
            }
            label.upcast()
        }
        Entry::TurnEnded {
            took,
            interrupted,
            account,
            model,
        } => {
            let mut parts: Vec<String> = [account.clone(), model.clone()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            parts.extend(took.map(duration));
            if *interrupted {
                parts.push("interrupted".to_owned());
            }
            let row = hbox(8);
            row.add_css_class("reply-footer");
            let mark = gtk::Label::new(Some("▣"));
            mark.add_css_class("reply-mark");
            row.append(&mark);
            let text = line_label(&parts.join(" · "));
            text.add_css_class("muted");
            row.append(&text);
            row.upcast()
        }
        Entry::TurnFailed { .. } => {
            use crate::failures::{Card, failure, time};
            let at = at?;
            let situation = cx.situation;
            let failure = failure(&cx.session.entries, at, situation.dismissed.contains(&at))?;
            let standing = failure.resolution.is_none();
            let waiting = situation
                .retry_at
                .filter(|_| standing && situation.waiting.contains(&at));
            if let Some(reset) = waiting {
                let label = line_label(&format!(
                    "Usage limit reached · sends when it resets at {}",
                    time(reset)
                ));
                label.add_css_class("notice");
                label.set_tooltip_text(Some(&failure.message));
                label.upcast()
            } else if standing && situation.status != SessionStatus::Archived {
                let card = Card::new(&failure, situation);
                let ask = Rc::clone(cx.ask_failure);
                crate::failures::card(&failure, &card, Rc::new(move |asked| ask(at, asked)))
                    .upcast()
            } else {
                let label = line_label(&failure.line());
                label.add_css_class(if standing || failure.class != ErrorClass::Auth {
                    "failure-line"
                } else {
                    "notice"
                });
                label.set_tooltip_text(Some(&failure.message));
                label.upcast()
            }
        }
        Entry::Switch(text) => {
            let row = hbox(12);
            row.add_css_class("switch-rule");
            row.add_css_class("block");
            let left = gtk::Separator::new(gtk::Orientation::Horizontal);
            let right = gtk::Separator::new(gtk::Orientation::Horizontal);
            for separator in [&left, &right] {
                separator.set_hexpand(true);
                separator.set_valign(gtk::Align::Center);
            }
            // An account's email breaks only after its "@", not mid-name.
            let label = gtk::Label::builder()
                .label(crate::design::unbroken(text))
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .justify(gtk::Justification::Center)
                .max_width_chars(60)
                .build();
            row.append(&left);
            row.append(&label);
            row.append(&right);
            row.upcast()
        }
        Entry::Resolved { approval, text } => {
            let label = line_label(&format!("{} {text}", if *approval { "△" } else { "?" }));
            label.add_css_class("notice");
            label.upcast()
        }
        Entry::Child { session_id, task } if cx.agent => crate::personal_agent::helper_card(
            session_id,
            task,
            cx.heads,
            cx.open_child,
            &cx.promote,
        )
        .upcast(),
        Entry::Child { .. } => {
            let children = crate::children::run(&cx.session.entries, at?)?;
            crate::children::card(&children, cx.heads, cx.open_child).upcast()
        }
        Entry::Report { summary, .. }
            if crate::children::stands(&cx.session.entries, at?, cx.heads) =>
        {
            let label = line_label(&format!("↳ report: {}", first_line(summary)));
            label.add_css_class("notice");
            label.set_margin_start(18);
            label.upcast()
        }
        Entry::Report { .. } => {
            let children = crate::children::reports_run(&cx.session.entries, at?, cx.heads)?;
            crate::children::reported(&children, cx.heads, cx.show_agents).upcast()
        }
        Entry::Pr(number) => {
            let pr = cx.session.prs.iter().find(|pr| pr.number == *number)?;
            pr_line(pr).upcast()
        }
        Entry::Artifact(artifact) => crate::artifacts::card(artifact, cx.artifacts).upcast(),
    };
    Some(widget)
}

/// The widget of `item`; `streaming` marks text still being written.
pub fn item(cx: &Context, item: &Item, streaming: bool) -> Option<gtk::Widget> {
    let widget: gtk::Widget = match &item.body {
        ItemBody::UserMessage { text, attachments } => {
            let images = (!attachments.is_empty()).then(|| cx.gallery.row(attachments));
            user_message(text, None, images.as_ref()).upcast()
        }
        ItemBody::AssistantMessage { text } => {
            let widget = assistant(text, streaming).upcast();
            crate::passage_comment::attach(&widget, cx.bottom);
            widget
        }
        ItemBody::Reasoning { text } => thought(cx, &item.id, text, streaming),
        ItemBody::ToolCall { name, input } => {
            match (item.parent_call_id.is_none())
                .then(|| crate::agents::Agent::of(cx.session, item))
                .flatten()
            {
                Some(agent) => crate::agents::card(&agent, cx.open_agent).upcast(),
                None => tool(cx, &item.id, name, input),
            }
        }
        ItemBody::ToolResult {
            call_id,
            output,
            is_error,
        } => {
            // Drawn with its call, unless the call is not in the transcript.
            if cx.session.tool_call(call_id).is_some() {
                return None;
            }
            let line = tool_line("›", "", first_line(&tools::clean(output)), &[]);
            if *is_error {
                line.add_css_class("failed");
            }
            line.upcast()
        }
        ItemBody::Unknown => return None,
    };
    Some(widget)
}

/// A prompt on a card behind the accent bar, its `images` over its text; `badge` marks one
/// not in the transcript yet.
pub fn user_message(text: &str, badge: Option<&str>, images: Option<&gtk::FlowBox>) -> gtk::Box {
    let card = vbox(6);
    card.add_css_class("user-message");
    card.add_css_class("block");
    if let Some(badge) = badge {
        card.add_css_class("queued");
        let label = gtk::Label::builder()
            .label(badge)
            .halign(gtk::Align::Start)
            .css_classes(["badge"])
            .build();
        card.append(&label);
    }
    if let Some(images) = images {
        card.append(images);
    }
    if !text.is_empty() {
        card.append(&wrapped(text, true));
    }
    card
}

/// The agent's Markdown, unframed; while it streams, a cursor ends it.
pub fn assistant(text: &str, streaming: bool) -> gtk::Box {
    let column = vbox(9);
    column.add_css_class("assistant");
    column.add_css_class("block");
    let mut blocks = markdown::blocks(text);
    if streaming {
        let cursor = " ▌";
        match blocks.last_mut() {
            Some(Block::Paragraph(text) | Block::Item(_, _, text)) => text.push_str(cursor),
            _ => blocks.push(Block::Paragraph(cursor.to_owned())),
        }
    }
    for block in blocks {
        let widget: gtk::Widget = match block {
            Block::Paragraph(markup) => markup_label(&markup).upcast(),
            Block::Heading(level, markup) => {
                let label = markup_label(&markup);
                label.add_css_class(&format!("heading-{}", level.min(3)));
                label.upcast()
            }
            Block::Item(marker, depth, markup) => {
                let row = hbox(8);
                row.set_margin_start(i32::try_from(depth).unwrap_or(0).saturating_mul(18));
                let marker = gtk::Label::builder()
                    .label(marker)
                    .valign(gtk::Align::Start)
                    .css_classes(["reply-mark"])
                    .build();
                row.append(&marker);
                row.append(&markup_label(&markup));
                row.upcast()
            }
            Block::Quote(markup) => {
                let label = markup_label(&markup);
                label.add_css_class("quote");
                label.upcast()
            }
            Block::Code(code) => {
                let label = wrapped(&code, true);
                label.add_css_class("mono");
                label.add_css_class("code");
                label.upcast()
            }
            Block::Rule => gtk::Separator::new(gtk::Orientation::Horizontal).upcast(),
        };
        column.append(&widget);
    }
    column
}

/// Reasoning: one line that expands to all of it.
fn thought(cx: &Context, id: &ItemId, text: &str, streaming: bool) -> gtk::Widget {
    let first = first_line(text);
    let summary = if streaming {
        "Thinking…".to_owned()
    } else {
        format!("Thought: {first}")
    };
    let header = gtk::Label::builder()
        .label(format!("+ {summary}"))
        .xalign(0.0)
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(["thought"])
        .build();
    let body = wrapped(text, true);
    body.add_css_class("thought");
    body.set_margin_start(14);
    foldable(cx, id, header.upcast(), body.upcast(), "foldable")
}

/// A header button that shows or hides `body`, remembered per item.
fn foldable(
    cx: &Context,
    id: &ItemId,
    header: gtk::Widget,
    body: gtk::Widget,
    class: &str,
) -> gtk::Widget {
    let column = vbox(4);
    column.add_css_class(class);
    let expanded = cx.expanded.borrow().contains(id);
    let revealer = gtk::Revealer::builder()
        .child(&body)
        .reveal_child(expanded)
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .build();
    let button = gtk::Button::builder()
        .child(&header)
        .css_classes(["flat", "tool-header"])
        .halign(gtk::Align::Fill)
        .build();
    let set = Rc::clone(cx.expanded);
    let id = id.clone();
    let shown = revealer.clone();
    button.connect_clicked(move |_| {
        let open = !shown.reveals_child();
        shown.set_reveal_child(open);
        let mut set = set.borrow_mut();
        if open {
            set.insert(id.clone());
        } else {
            set.remove(&id);
        }
    });
    column.append(&button);
    column.append(&revealer);
    column.upcast()
}

/// A tool call as one row: glyph, tool, what it works on, how long it took and how it
/// went. One with output, a diff, content or a todo list has a chevron and expands to it.
fn tool(cx: &Context, id: &ItemId, name: &str, input: &Value) -> gtk::Widget {
    let session = cx.session;
    let worktree = session.worktree.as_str();
    let result = session.result(id);
    let output = result.map(|(output, _)| tools::clean(output));
    let failed = result.is_some_and(|(_, error)| error);
    let approval = session.tool_approval(id);
    let (mut label, args) = tools::summary(name, input, output.as_deref(), worktree);
    let kind = tools::kind(name);
    let mut extra = Vec::new();
    let mut diff_lines = Vec::new();
    if kind == Kind::Edit {
        diff_lines = tools::diff(name, input);
        let added = diff_lines
            .iter()
            .filter(|l| matches!(l, Diff::Added(_)))
            .count();
        let removed = diff_lines
            .iter()
            .filter(|l| matches!(l, Diff::Removed(_)))
            .count();
        extra.push((format!("+{added}"), "added-count"));
        extra.push((format!("−{removed}"), "removed-count"));
    }
    if kind == Kind::Shell
        && let Some(description) = tools::arg(input, "description")
    {
        label = description.to_owned();
    }
    let output = output.unwrap_or_default();
    let has_output = !output.trim().is_empty();
    let body = match kind {
        _ if failed && has_output => Some(Body::Output(output, tools::OUTPUT_LINES)),
        Kind::Shell | Kind::Other if has_output => {
            let cap = if kind == Kind::Shell {
                tools::OUTPUT_LINES
            } else {
                tools::OTHER_LINES
            };
            Some(Body::Output(output, cap))
        }
        Kind::Edit if !diff_lines.is_empty() => Some(Body::Diff(diff_lines)),
        Kind::Write => {
            let content = tools::clean(tools::arg(input, "content").unwrap_or_default());
            (!content.trim().is_empty()).then_some(Body::Output(content, usize::MAX))
        }
        Kind::Todo => Some(Body::Todos(tools::todos(input))),
        _ => None,
    };

    let line = tool_line(tools::glyph(name), &label, &args, &extra);
    let status = match approval {
        Some(ToolApproval::Pending) => {
            line.add_css_class("pending");
            Status::Text("awaiting approval", "pending")
        }
        Some(ToolApproval::Denied) => {
            line.add_css_class("denied");
            strike(&line);
            Status::Text("denied", "muted")
        }
        _ if failed => {
            line.add_css_class("failed");
            Status::Text("✗", "failed")
        }
        _ if result.is_some() => Status::Text("✓", "muted"),
        // A call whose turn ended without its result never finishes.
        _ if session.running() => Status::Running,
        _ => Status::None,
    };
    let spacer = gtk::Box::builder().hexpand(true).build();
    line.append(&spacer);
    if let Some(took) = session.took(id).filter(|took| *took > 0) {
        line.append(
            &gtk::Label::builder()
                .label(duration(took))
                .valign(gtk::Align::Start)
                .css_classes(["tool-took"])
                .build(),
        );
    }
    let mark: gtk::Widget = match status {
        Status::Text(text, class) => gtk::Label::builder()
            .label(text)
            .valign(gtk::Align::Start)
            .css_classes(["tool-status", class])
            .build()
            .upcast(),
        Status::Running => {
            let spinner = gtk::Spinner::builder()
                .spinning(true)
                .valign(gtk::Align::Start)
                .css_classes(["tool-status"])
                .build();
            spinner.set_tooltip_text(Some("Running"));
            spinner.upcast()
        }
        Status::None => gtk::Box::new(gtk::Orientation::Horizontal, 0).upcast(),
    };
    line.append(&mark);
    let chevron = gtk::Image::builder()
        .icon_name("pan-end-symbolic")
        .valign(gtk::Align::Start)
        .css_classes(["tool-chevron"])
        .build();
    line.append(&chevron);
    let Some(body) = body else {
        // Its place is kept, so every row's status lines up.
        chevron.set_opacity(0.0);
        line.add_css_class("tool-row");
        return line.upcast();
    };
    expandable(cx, id, line, chevron, body, failed)
}

/// How a tool call stands, at the end of its row.
enum Status {
    Text(&'static str, &'static str),
    Running,
    None,
}

/// What a tool call expands to, and how many lines of it show before `… N more lines`.
enum Body {
    Output(String, usize),
    Diff(Vec<Diff>),
    Todos(Vec<(String, String)>),
}

/// A tool call's row as a button that shows or hides its body, remembered per item. The
/// body is built when first shown.
fn expandable(
    cx: &Context,
    id: &ItemId,
    line: gtk::Box,
    chevron: gtk::Image,
    body: Body,
    failed: bool,
) -> gtk::Widget {
    let column = vbox(0);
    column.add_css_class("tool");
    let button = gtk::Button::builder()
        .child(&line)
        .css_classes(["flat", "tool-header"])
        .tooltip_text("Show the output")
        .build();
    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .build();
    column.append(&button);
    column.append(&revealer);
    let body = Rc::new(body);
    let show = {
        let full = Rc::clone(cx.full);
        let id = id.clone();
        let button = button.clone();
        move |open: bool| {
            if open && revealer.child().is_none() {
                revealer.set_child(Some(&body_widget(&id, &body, &full, failed)));
            }
            revealer.set_reveal_child(open);
            chevron.set_icon_name(Some(if open {
                "pan-down-symbolic"
            } else {
                "pan-end-symbolic"
            }));
            button.set_tooltip_text(Some(if open {
                "Hide the output"
            } else {
                "Show the output"
            }));
        }
    };
    show(cx.expanded.borrow().contains(id));
    let set = Rc::clone(cx.expanded);
    let id = id.clone();
    button.connect_clicked(move |_| {
        let open = {
            let mut set = set.borrow_mut();
            let open = !set.contains(&id);
            if open {
                set.insert(id.clone());
            } else {
                set.remove(&id);
            }
            open
        };
        show(open);
    });
    column.upcast()
}
/// A tool call's body: its output, diff or todo list on a card, the first lines of a long
/// one until `… N more lines` shows the rest, remembered in `full`.
fn body_widget(
    id: &ItemId,
    body: &Rc<Body>,
    full: &Rc<RefCell<HashSet<ItemId>>>,
    failed: bool,
) -> gtk::Widget {
    let card = vbox(2);
    card.add_css_class("tool-body");
    if failed {
        card.add_css_class("failed");
    }
    if let Body::Todos(todos) = &**body {
        let list = vbox(2);
        list.add_css_class("todos");
        for (text, status) in todos {
            let (mark, class) = match status.as_str() {
                "completed" => ("✓", "state-done"),
                "in_progress" => ("•", "state-running"),
                _ => (" ", "muted"),
            };
            let row = hbox(6);
            row.append(
                &gtk::Label::builder()
                    .label(format!("[{mark}]"))
                    .valign(gtk::Align::Start)
                    .css_classes(["mono", class])
                    .build(),
            );
            row.append(&wrapped(text, false));
            list.append(&row);
        }
        card.append(&list);
        return card.upcast();
    }
    let content = vbox(0);
    card.append(&content);
    let more = gtk::Button::builder()
        .css_classes(["flat", "more"])
        .halign(gtk::Align::Start)
        .build();
    card.append(&more);
    let fill = {
        let content = content.clone();
        let more = more.clone();
        let body = Rc::clone(body);
        move |all: bool| {
            while let Some(child) = content.first_child() {
                content.remove(&child);
            }
            let (shown, total, cap) = match &*body {
                Body::Output(text, cap) => {
                    let total = text.lines().count();
                    let shown = if all { total } else { total.min(*cap) };
                    let text: Vec<&str> = text.lines().take(shown).collect();
                    let label = output_label(&text.join("\n"));
                    label.add_css_class("output");
                    content.append(&label);
                    (shown, total, *cap)
                }
                Body::Diff(lines) => {
                    let total = lines.len();
                    let shown = if all {
                        total
                    } else {
                        total.min(tools::DIFF_LINES)
                    };
                    content.append(&diff(&lines[..shown]));
                    (shown, total, tools::DIFF_LINES)
                }
                Body::Todos(_) => (0, 0, 0),
            };
            let hidden = total - shown;
            more.set_visible(hidden > 0 || total > cap);
            more.set_label(&if hidden > 0 {
                format!(
                    "… {hidden} more {}",
                    if hidden == 1 { "line" } else { "lines" }
                )
            } else {
                "Show less".to_owned()
            });
        }
    };
    fill(full.borrow().contains(id));
    let full = Rc::clone(full);
    let id = id.clone();
    more.connect_clicked(move |_| {
        let all = {
            let mut full = full.borrow_mut();
            let all = !full.contains(&id);
            if all {
                full.insert(id.clone());
            } else {
                full.remove(&id);
            }
            all
        };
        fill(all);
    });
    card.upcast()
}

/// Diff lines: a sign column and the text, added and removed lines on their colours.
fn diff(lines: &[Diff]) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.add_css_class("diff");
    for line in lines {
        let (sign, text, class) = match line {
            Diff::Added(text) => ("+", text.as_str(), Some("added")),
            Diff::Removed(text) => ("−", text.as_str(), Some("removed")),
            Diff::Context(text) => (" ", text.as_str(), None),
            Diff::Gap => {
                let gap = gtk::Label::builder()
                    .label("⋯")
                    .xalign(0.0)
                    .css_classes(["mono", "diff-gap"])
                    .build();
                column.append(&gap);
                continue;
            }
        };
        let row = hbox(0);
        row.add_css_class("diff-line");
        if let Some(class) = class {
            row.add_css_class(class);
        }
        let sign = gtk::Label::builder()
            .label(sign)
            .xalign(0.0)
            .valign(gtk::Align::Start)
            .css_classes(["mono", "diff-sign"])
            .build();
        row.append(&sign);
        let text = output_label(&tools::clean(text));
        row.append(&text);
        column.append(&row);
    }
    column
}

/// The one-line form of a tool call: glyph, label, arguments, and extra counts.
pub fn tool_line(glyph: &str, label: &str, args: &str, extra: &[(String, &str)]) -> gtk::Box {
    let row = hbox(8);
    row.add_css_class("tool-line");
    let glyph = gtk::Label::builder()
        .label(glyph)
        .xalign(0.5)
        .valign(gtk::Align::Start)
        .css_classes(["tool-glyph"])
        .build();
    row.append(&glyph);
    if !label.is_empty() {
        let label = gtk::Label::builder()
            .label(label)
            .valign(gtk::Align::Start)
            .css_classes(["tool-label"])
            .build();
        row.append(&label);
    }
    if !args.is_empty() {
        let args = gtk::Label::builder()
            .label(args)
            .xalign(0.0)
            .hexpand(extra.is_empty())
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .valign(gtk::Align::Start)
            .css_classes(["tool-args"])
            .build();
        row.append(&args);
    }
    for (text, class) in extra {
        let label = gtk::Label::builder()
            .label(text.as_str())
            .valign(gtk::Align::Start)
            .css_classes([*class])
            .build();
        row.append(&label);
    }
    row
}

/// Strikes through a denied call's label and arguments.
fn strike(line: &gtk::Box) {
    let mut child = line.first_child();
    while let Some(widget) = child {
        if let Some(label) = widget.downcast_ref::<gtk::Label>()
            && !label.has_css_class("tool-glyph")
        {
            let attrs = pango::AttrList::new();
            attrs.insert(pango::AttrInt::new_strikethrough(true));
            label.set_attributes(Some(&attrs));
        }
        child = widget.next_sibling();
    }
}

/// A linked pull request: number, state, checks and title.
fn pr_line(pr: &PullRequest) -> gtk::Box {
    let state = match pr.state {
        PrState::Open => "open",
        PrState::Draft => "draft",
        PrState::Merged => "merged",
        PrState::Closed => "closed",
    };
    let mut args = vec![state.to_owned()];
    if matches!(pr.state, PrState::Open | PrState::Draft) {
        args.push(
            match pr.ci {
                CiStatus::Passing => "ci ✓",
                CiStatus::Failing => "ci ✗",
                CiStatus::Pending => "ci …",
                CiStatus::None => "",
            }
            .to_owned(),
        );
        if pr.review == ReviewStatus::ChangesRequested {
            args.push("changes requested".to_owned());
        }
    }
    args.push(pr.title.clone());
    args.retain(|arg| !arg.is_empty());
    let line = tool_line("⎇", &format!("#{}", pr.number), &args.join(" · "), &[]);
    line.set_tooltip_text(Some(&pr.url));
    line
}

pub fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

pub fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// A one-line label that wraps rather than truncates.
pub fn line_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .build()
}

/// Plain wrapped text, selectable when `selectable`.
pub fn wrapped(text: &str, selectable: bool) -> gtk::Label {
    let label = line_label(text);
    label.set_selectable(selectable);
    // A selectable label would take the focus, and select all of itself on it.
    label.set_focusable(false);
    label
}

fn markup_label(markup: &str) -> gtk::Label {
    let label = wrapped("", true);
    label.set_markup(markup);
    label
}

/// Tool output or code: monospace, wrapped at any character so nothing overflows.
fn output_label(text: &str) -> gtk::Label {
    let label = wrapped(text, true);
    label.add_css_class("mono");
    label.set_hexpand(true);
    label
}

/// The visible labels' texts as they read, without the joiners and breaks `unbroken` adds.
#[cfg(test)]
pub fn texts(widget: &gtk::Widget) -> Vec<String> {
    let mut out = Vec::new();
    let mut child = widget.first_child();
    while let Some(widget) = child {
        match widget.downcast_ref::<gtk::Label>() {
            Some(label) if label.get_visible() => {
                if !label.text().is_empty() {
                    out.push(
                        label
                            .text()
                            .chars()
                            .filter(|c| !matches!(c, '\u{2060}' | '\u{200B}'))
                            .collect(),
                    );
                }
            }
            _ if widget.get_visible() => {
                if let Some(revealer) = widget.downcast_ref::<gtk::Revealer>()
                    && !revealer.reveals_child()
                {
                    child = widget.next_sibling();
                    continue;
                }
                out.extend(texts(&widget));
            }
            _ => {}
        }
        child = widget.next_sibling();
    }
    out
}
