//! The desktop's bottom bar, a [`ModeBar`], as Herdr's mode bar: the mode badge, what waits
//! on the user or a notice, the keys that work right now (each a tap), and each machine's
//! connection at the right end. While the leader waits, a popup over the bar lists its keys.
//!
//! ```text
//!  PROMPT  enter send  alt+enter newline  esc navigate  ctrl+x leader        ● box  ● m2
//! ```

use herder_protocol::ApprovalDecision;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::action::Action;
use crate::app::{App, Focus};
use crate::compose::Act;
use crate::keys::{self, LEADER};
use crate::machines::PanelEdit;
use crate::mouse::{self, Click, Hits};
use crate::nav::Mode;
use crate::secrets::Pick;
use crate::ui::Tone;
use crate::ui::badge;
use crate::ui::hints::{Hint, ModeBar};
use crate::ui::state::{self, State};
use crate::ui::{GAP, Ui};

/// The bar in `area`'s first row.
pub(super) fn draw(frame: &mut Frame, area: Rect, app: &App, hits: &mut Hits) {
    let ui = app.ui();
    let mut lead = Vec::new();
    if let Some(mode) = app.mode() {
        // Typing goes in the accent, as focus does; the other modes are neutral, and a
        // question for the user shows as its dot beside the count.
        lead.push(match mode {
            Mode::Prompt => badge::solid(ui, mode.label(), ui.theme.primary),
            Mode::Approval | Mode::Navigate | Mode::Leader => badge::neutral(ui, mode.label()),
        });
    }
    let waiting = app.waiting().len();
    if let Some(notice) = &app.notice {
        lead.push(Span::raw(" ".repeat(GAP)));
        lead.push(Span::styled(notice.clone(), ui.tone(Tone::Warning)));
    } else if waiting > 0 && app.focus != Focus::Inbox {
        lead.push(Span::raw(" ".repeat(GAP)));
        lead.push(state::dot(ui, State::NeedsYou));
        lead.push(Span::styled(format!(" {waiting} waiting"), ui.secondary()));
    }
    let hints = hints(app);
    let shown: Vec<Hint> = hints.iter().map(|(hint, _)| hint.clone()).collect();
    let placed = ModeBar::new(ui, &shown)
        .lead(Line::from(lead))
        .machines(connections(app, ui))
        .render(area, frame.buffer_mut());
    for (at, rect) in placed {
        if let Some(click) = &hints[at].1 {
            hits.click(rect, click.clone());
        }
    }
}

/// Each machine's connection mark and name, as the bar shows them: `● box  ◌ m2  ✗ hub`.
pub(super) fn connections(app: &App, ui: Ui) -> Vec<(Span<'static>, String)> {
    app.machines
        .iter()
        .map(|machine| {
            let (mark, color) = super::add_machine::connection_mark(ui, machine);
            (
                Span::styled(mark, Style::new().fg(color)),
                machine.name.clone(),
            )
        })
        .collect()
}

/// The keys that work now, for the mode and what has focus; each with its tap where one key
/// does it.
fn hints(app: &App) -> Vec<(Hint, Option<Click>)> {
    let hint = |key: &'static str, label: &'static str| (Hint::new(key, label), None);
    let tap = |key: &'static str, label: &'static str, code: KeyCode| {
        (Hint::new(key, label), Some(mouse::key(code)))
    };
    let act = |key: &'static str, label: &'static str, action: Action| {
        (Hint::new(key, label), Some(Click::Act(action)))
    };
    let char = |c: char| KeyCode::Char(c);
    let leader = act("ctrl+x", "leader", Action::Leader);
    // Help is every bar's last hint, which the bar never leaves out; where `?` types, the
    // leader's `?` opens it.
    let help = tap("?", "help", char('?'));
    let typing_help = act("ctrl+x ?", "help", Action::ToggleHelp);
    let running = app.open_session().is_some_and(|s| s.turn.is_some());
    let stop = act("ctrl+c", "stop", Action::Compose(Act::CtrlC));
    let secrets = app
        .machine_panel
        .as_ref()
        .and_then(|panel| panel.secrets.as_ref())
        .filter(|secrets| secrets.dialog.is_none());
    if let Some(secrets) = secrets
        && app.mode().is_none()
    {
        let mut hints = vec![hint("j/k", "move"), tap("n", "new set", char('n'))];
        if let Some(pick) = secrets.pick() {
            if matches!(pick, Pick::Secret { .. }) {
                hints.push(tap("e", "replace", char('e')));
            }
            hints.extend([
                tap("a", "add secret", char('a')),
                tap("s", "hosts", char('s')),
                tap("d", "delete", char('d')),
            ]);
        }
        hints.extend([
            tap("r", "reload", char('r')),
            tap("esc", "back", KeyCode::Esc),
            help,
        ]);
        return hints;
    }
    if app
        .machine_panel
        .as_ref()
        .is_some_and(|panel| panel.usage.is_some())
        && app.mode().is_none()
    {
        return vec![
            hint("j/k", "move"),
            tap("enter", "open", KeyCode::Enter),
            tap("p", "period", char('p')),
            tap("r", "reload", char('r')),
            tap("esc", "back", KeyCode::Esc),
            help,
        ];
    }
    if let Some(remote) = app
        .machine_panel
        .as_ref()
        .and_then(|panel| panel.remote.as_ref())
        && app.mode().is_none()
    {
        if remote.prompt.is_some() {
            return vec![
                tap("enter", "go on", KeyCode::Enter),
                tap("esc", "cancel", KeyCode::Esc),
            ];
        }
        return vec![
            hint("j/k", "move"),
            tap("i", "import", char('i')),
            tap("d", "remove", char('d')),
            tap("w", "WireGuard", char('w')),
            tap("c", "Cloudflare", char('c')),
            tap("l", "relay", char('l')),
            tap("h", "tunnel", char('h')),
            tap("r", "reload", char('r')),
            tap("esc", "back", KeyCode::Esc),
            help,
        ];
    }
    if let Some(web) = app
        .machine_panel
        .as_ref()
        .and_then(|panel| panel.web.as_ref())
        && app.mode().is_none()
    {
        if web.prompt.is_some() {
            return vec![
                tap("enter", "go on", KeyCode::Enter),
                tap("esc", "cancel", KeyCode::Esc),
            ];
        }
        if web.unpublishing.is_some() {
            return vec![
                tap("y", "unpublish", char('y')),
                tap("n", "keep", char('n')),
            ];
        }
        let mut hints = Vec::new();
        if !web.deployment() {
            hints.extend([
                tap("e", "on/off", char('e')),
                tap("l", "listener", char('l')),
                tap("u", "URL", char('u')),
                tap("t", "retention", char('t')),
                tap("s", "storage", char('s')),
            ]);
        }
        hints.extend([
            tap("c", "check", char('c')),
            hint("j/k", "move"),
            tap("d", "unpublish", char('d')),
            tap("r", "reload", char('r')),
            tap("esc", "back", KeyCode::Esc),
            help,
        ]);
        return hints;
    }
    match app.mode() {
        // The fleet and the accounts are views, whose keys the bar shows.
        None if app.machine_panel.as_ref().is_some_and(|panel| {
            panel.add.is_none()
                && panel.account.is_none()
                && panel.backup.is_none()
                && panel.secrets.is_none()
                && panel.usage.is_none()
                && panel.remote.is_none()
                && panel.web.is_none()
        }) =>
        {
            match app
                .machine_panel
                .as_ref()
                .and_then(|panel| panel.edit.as_ref())
            {
                Some(PanelEdit::Rename(_)) => vec![
                    tap("enter", "save on this device", KeyCode::Enter),
                    tap("esc", "cancel", KeyCode::Esc),
                ],
                Some(PanelEdit::Forget) => vec![
                    tap("y", "forget on this device", char('y')),
                    tap("n", "keep", char('n')),
                ],
                Some(PanelEdit::Public(_)) => vec![
                    tap("enter", "save for every device", KeyCode::Enter),
                    tap("esc", "cancel", KeyCode::Esc),
                ],
                Some(PanelEdit::Routes(_)) => vec![
                    hint("j/k", "move"),
                    tap("space", "auto · only this · never", char(' ')),
                    tap("K", "earlier", char('K')),
                    tap("J", "later", char('J')),
                    tap("s", "sign in", char('s')),
                    tap("esc", "done", KeyCode::Esc),
                ],
                None => {
                    let mut hints = vec![
                        hint("j/k", "move"),
                        tap("a", "add machine", char('a')),
                        tap("n", "add account", char('n')),
                        tap("e", "rename", char('e')),
                    ];
                    // A hub backs nothing up; its secrets and its logins' usage are there.
                    if app.on_hub() {
                        hints.push(tap("s", "secrets", char('s')));
                        hints.push(tap("u", "usage", char('u')));
                        hints.push(tap("w", "remote", char('w')));
                        hints.push(tap("l", "web", char('l')));
                    } else {
                        hints.push(tap("b", "backup", char('b')));
                    }
                    hints.extend([
                        tap("d", "forget", char('d')),
                        tap("r", "reconnect", char('r')),
                        tap("esc", "back", KeyCode::Esc),
                        help,
                    ]);
                    hints
                }
            }
        }
        None if let Some(removing) = app
            .account_screen
            .as_ref()
            .and_then(|screen| screen.removing.as_ref()) =>
        {
            // The key names where the account goes from: that machine only.
            let machine = app
                .machines
                .iter()
                .find(|machine| machine.host_id == removing.host_id)
                .map_or_else(
                    || removing.host_id.to_string(),
                    |machine| machine.name.clone(),
                );
            vec![
                (
                    Hint::new("y", format!("remove from {machine}")),
                    Some(mouse::key(char('y'))),
                ),
                tap("n", "keep", char('n')),
            ]
        }
        None if app
            .account_screen
            .as_ref()
            .is_some_and(|screen| screen.adding.is_none()) =>
        {
            let mut hints = vec![hint("j/k", "move"), tap("n", "add account", char('n'))];
            if app.on_account() {
                hints.push(tap("l", "log in again", char('l')));
            }
            if app.on_removable_account() {
                hints.push(tap("d", "remove", char('d')));
            }
            hints.extend([
                tap("r", "reconnect", char('r')),
                tap("esc", "back", KeyCode::Esc),
                help,
            ]);
            hints
        }
        // A dialog shows its own keys; this is its tap to close.
        None => vec![tap("esc", "close", KeyCode::Esc)],
        Some(Mode::Leader) => vec![tap("esc", "cancel", KeyCode::Esc), help],
        // An approval takes the prompt's place, and its keys.
        Some(Mode::Prompt) if app.open_session().is_some_and(|s| !s.approvals.is_empty()) => {
            let mut hints = vec![
                act(
                    "y",
                    "allow",
                    Action::Compose(Act::Approve(ApprovalDecision::Allow)),
                ),
                act(
                    "n",
                    "deny",
                    Action::Compose(Act::Approve(ApprovalDecision::Deny)),
                ),
                hint("←/→", "choose"),
                tap("enter", "confirm", KeyCode::Enter),
                tap("f", "full", char('f')),
                tap("esc", "navigate", KeyCode::Esc),
            ];
            if running {
                hints.push(stop);
            }
            hints.push(typing_help);
            hints
        }
        Some(Mode::Prompt) => {
            let mut hints = vec![
                tap("enter", "send", KeyCode::Enter),
                (
                    Hint::new("alt+enter", "newline"),
                    Some(Click::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))),
                ),
                hint("/", "commands"),
                hint("@", "mention"),
                tap("esc", "navigate", KeyCode::Esc),
            ];
            if running {
                hints.push(stop);
            }
            hints.extend([leader, typing_help]);
            hints
        }
        Some(Mode::Approval) => {
            let asks_approval = app.open_session().is_some_and(|s| !s.approvals.is_empty());
            let mut hints = if asks_approval {
                vec![
                    act(
                        "y",
                        "allow",
                        Action::Compose(Act::Approve(ApprovalDecision::Allow)),
                    ),
                    act(
                        "n",
                        "deny",
                        Action::Compose(Act::Approve(ApprovalDecision::Deny)),
                    ),
                ]
            } else {
                vec![hint("1-9", "pick"), tap("i", "type an answer", char('i'))]
            };
            hints.extend([tap("esc", "navigate", KeyCode::Esc), leader, help]);
            hints
        }
        Some(Mode::Navigate) if app.machines.is_empty() => vec![
            tap("a", "add a machine", char('a')),
            tap("q", "quit", char('q')),
            help,
        ],
        Some(Mode::Navigate) => match app.focus {
            Focus::Sessions => vec![
                hint("j/k", "move"),
                tap("enter", "open", KeyCode::Enter),
                tap("n", "new", char('n')),
                tap("v", "group", char('v')),
                tap("z", "fold", char('z')),
                tap(":", "commands", char(':')),
                leader,
                help,
            ],
            Focus::Transcript | Focus::Composer => {
                let mut hints = vec![
                    tap("i", "write", char('i')),
                    hint("j/k", "scroll"),
                    hint("[ ]", "items"),
                    tap("e", "expand", char('e')),
                    tap("c", "copy", char('c')),
                ];
                if app.open_session().is_some_and(has_images) {
                    hints.extend([
                        tap("o", "open images", char('o')),
                        tap("w", "save", char('w')),
                    ]);
                }
                hints.push(tap("esc", "sidebar", KeyCode::Esc));
                if running {
                    hints.push(stop);
                }
                hints.extend([
                    tap("s", "switch", char('s')),
                    tap("p", "prs", char('p')),
                    leader,
                    help,
                ]);
                hints
            }
            Focus::Tasks => vec![
                hint("j/k", "move"),
                tap("enter", "open", KeyCode::Enter),
                tap("esc", "chat", KeyCode::Esc),
                leader,
                help,
            ],
            Focus::Prs => vec![
                hint("j/k", "move"),
                tap("enter", "browser", KeyCode::Enter),
                tap("x", "unlink", char('x')),
                tap("L", "link", char('L')),
                tap("esc", "chat", KeyCode::Esc),
                help,
            ],
            Focus::AllPrs => vec![
                hint("j/k", "move"),
                tap("enter", "browser", KeyCode::Enter),
                tap("l", "session", char('l')),
                tap("x", "unlink", char('x')),
                tap("esc", "back", KeyCode::Esc),
                help,
            ],
            Focus::Inbox if app.inbox.answer.is_some() => vec![
                tap("enter", "send", KeyCode::Enter),
                tap("esc", "cancel", KeyCode::Esc),
                typing_help,
            ],
            Focus::Board => vec![
                hint("j/k", "move"),
                tap("enter", "open", KeyCode::Enter),
                tap("esc", "back", KeyCode::Esc),
                help,
            ],
            Focus::Inbox => vec![
                hint("j/k", "move"),
                hint("1-9", "pick"),
                hint("y/n", "allow/deny"),
                tap("enter", "answer", KeyCode::Enter),
                tap("l", "open", char('l')),
                tap("esc", "back", KeyCode::Esc),
                help,
            ],
        },
    }
}

/// While the leader waits: a popup over the bottom-left of `area` listing what each key
/// after `ctrl+x` does.
pub(super) fn leader_popup(frame: &mut Frame, area: Rect, app: &App) {
    if app.leader.is_none() {
        return;
    }
    let ui = app.ui();
    let mut entries: Vec<(String, &str)> = LEADER
        .iter()
        .map(|bind| (keys::names(bind.keys), bind.does))
        .collect();
    entries.push(("1-9".to_owned(), "attention row"));
    let cell = entries
        .iter()
        .map(|(key, label)| key.chars().count() + 1 + label.len())
        .max()
        .unwrap_or(0)
        + GAP;
    // Columns of entries, as many as fit the popup's width, read down.
    let max_width = usize::from(area.width.saturating_sub(4)).min(4 * cell);
    let columns = (max_width / cell).max(1);
    let rows = entries.len().div_ceil(columns);
    let mut lines = vec![Line::default(); rows];
    for (at, (key, label)) in entries.iter().enumerate() {
        let line = &mut lines[at % rows];
        let pad = cell - (key.chars().count() + 1 + label.len());
        line.spans.push(Span::styled(key.clone(), ui.accent()));
        line.spans.push(Span::styled(
            format!(" {label}{}", " ".repeat(pad)),
            ui.text(),
        ));
    }
    let width = u16::try_from(columns * cell + 2 + 1)
        .unwrap_or(u16::MAX)
        .min(area.width);
    let height = u16::try_from(rows + 2).unwrap_or(u16::MAX).min(area.height);
    // Full width on a phone, so nothing under it peeks out at its side.
    let (x, width) = if area.width < super::NARROW {
        (area.x, area.width)
    } else {
        (area.x + 1, width)
    };
    let popup = Rect::new(x, area.bottom().saturating_sub(height), width, height);
    // Lined in Unicode; in ASCII a menu panel, its title on its first row.
    let block = super::pane(app)
        .border_style(ui.border(true))
        .style(Style::new().bg(ui.theme.background_menu))
        .title(Span::styled(" ctrl+x ", ui.strong()))
        .padding(ratatui::widgets::Padding::horizontal(1));
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(block), popup);
}

/// Whether a prompt of `session` carries images.
fn has_images(session: &crate::session::Session) -> bool {
    session.entries.iter().any(|entry| {
        matches!(entry, crate::session::Entry::Item(item)
            if matches!(&item.body, herder_protocol::ItemBody::UserMessage { attachments, .. }
                if !attachments.is_empty()))
    })
}
