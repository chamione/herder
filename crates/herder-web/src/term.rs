//! A terminal emulator for the web app's terminal screen: the `vt100` crate keeps the screen
//! from the shell's output, and this module turns it into styled runs of text per row, which
//! the page draws as spans, and a key a person presses into the bytes a terminal sends.
//!
//! The page has no JavaScript of its own (docs/specs/web-app.md), so the emulator is Rust; and
//! its Content-Security-Policy allows no inline styles, so the 16 ANSI colours are classes of
//! `terminal.css`, and only other colours are set through the CSSOM.

use std::num::NonZeroU16;

/// Lines kept above the screen, to scroll back to.
const SCROLLBACK: usize = 2000;

/// One terminal's screen, fed with what the shell writes.
pub struct Emulator {
    parser: vt100::Parser,
}

/// A colour of a run of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// The terminal's default foreground.
    Fg,
    /// The terminal's default background.
    Bg,
    /// One of the 16 ANSI colours, which the page's palette sets.
    Ansi(u8),
    /// Any other colour.
    Rgb(u8, u8, u8),
}

impl Color {
    /// The CSS colour of an [`Color::Rgb`]; `None` for those the classes set.
    pub fn css(self) -> Option<String> {
        match self {
            Self::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
            _ => None,
        }
    }
}

/// How a run of text looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    /// The cursor is on it.
    pub cursor: bool,
}

impl Style {
    const PLAIN: Self = Self {
        fg: Color::Fg,
        bg: Color::Bg,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        cursor: false,
    };

    /// The span's classes: its palette colours and attributes.
    pub fn classes(&self) -> String {
        let mut classes = Vec::new();
        match self.fg {
            Color::Ansi(n) => classes.push(format!("fg-{n}")),
            Color::Bg => classes.push("fg-bg".to_owned()),
            Color::Fg | Color::Rgb(..) => {}
        }
        match self.bg {
            Color::Ansi(n) => classes.push(format!("bg-{n}")),
            Color::Fg => classes.push("bg-fg".to_owned()),
            Color::Bg | Color::Rgb(..) => {}
        }
        for (on, class) in [
            (self.bold, "bold"),
            (self.dim, "dim"),
            (self.italic, "italic"),
            (self.underline, "underline"),
            (self.cursor, "cursor"),
        ] {
            if on {
                classes.push(class.to_owned());
            }
        }
        classes.join(" ")
    }
}

/// Text of one style, within a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub style: Style,
    pub text: String,
}

/// What the shell asked of the keyboard, for [`key_bytes`] and pasting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    /// Arrow keys send their application sequences (`ESC O A`).
    pub application_cursor: bool,
    /// Pasted text is bracketed, so the shell knows it was not typed.
    pub bracketed_paste: bool,
}

impl Emulator {
    /// A blank screen of `cols` by `rows`.
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vt100::Parser::new(nonzero(rows), nonzero(cols), SCROLLBACK),
        }
    }

    /// Takes what the shell wrote.
    pub fn process(&mut self, data: &[u8]) {
        self.parser.process(data);
    }

    /// Forgets everything drawn, keeping the size: the daemon replays its scrollback next.
    pub fn reset(&mut self) {
        let (rows, cols) = self.parser.screen().size();
        self.parser = vt100::Parser::new(rows, cols, SCROLLBACK);
    }

    /// Resizes the screen; whether its size changed.
    pub fn resize(&mut self, cols: u16, rows: u16) -> bool {
        if self.size() == (cols, rows) {
            return false;
        }
        self.parser.set_size(nonzero(rows), nonzero(cols));
        true
    }

    /// Its size: columns, rows.
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (cols.get(), rows.get())
    }

    /// Scrolls the view `lines` further back (negative: forward), within the scrollback;
    /// whether it moved.
    pub fn scroll(&mut self, lines: i32) -> bool {
        let screen = self.parser.screen_mut();
        let now = screen.scrollback();
        let to = now.saturating_add_signed(lines as isize);
        screen.set_scrollback(to);
        screen.scrollback() != now
    }

    /// Back to the live screen, as typing does.
    pub fn scroll_to_end(&mut self) -> bool {
        self.scroll(i32::MIN)
    }

    /// What the shell asked of the keyboard.
    pub fn modes(&self) -> Modes {
        let screen = self.parser.screen();
        Modes {
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
        }
    }

    /// The screen's rows as runs of text, the cursor's cell its own run while it shows.
    pub fn rows(&self) -> Vec<Vec<Run>> {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let cursor = !screen.hide_cursor() && screen.scrollback() == 0;
        (0..rows.get())
            .map(|row| {
                let mut runs: Vec<Run> = Vec::new();
                for col in 0..cols.get() {
                    let Some(cell) = screen.cell(row, col) else {
                        continue;
                    };
                    if cell.is_wide_continuation() {
                        continue;
                    }
                    let mut style = style(cell);
                    style.cursor = cursor && row == cursor_row && col == cursor_col;
                    let text = match cell.contents() {
                        "" => " ",
                        text => text,
                    };
                    match runs.last_mut() {
                        Some(last) if last.style == style => last.text.push_str(text),
                        _ => runs.push(Run {
                            style,
                            text: text.to_owned(),
                        }),
                    }
                }
                runs
            })
            .collect()
    }

    /// The screen's text, its rows trimmed.
    pub fn text(&self) -> String {
        self.parser.screen().contents()
    }
}

fn nonzero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

fn style(cell: &vt100::Cell) -> Style {
    let mut fg = color(cell.fgcolor(), Color::Fg);
    let mut bg = color(cell.bgcolor(), Color::Bg);
    if cell.inverse() {
        std::mem::swap(&mut fg, &mut bg);
    }
    Style {
        fg,
        bg,
        bold: cell.bold(),
        dim: cell.dim(),
        italic: cell.italic(),
        underline: cell.underline(),
        ..Style::PLAIN
    }
}

fn color(color: vt100::Color, default: Color) -> Color {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Idx(n) if n < 16 => Color::Ansi(n),
        vt100::Color::Idx(n) => {
            let (r, g, b) = xterm_256(n);
            Color::Rgb(r, g, b)
        }
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// xterm's colour `n` of its 256, for `n` from 16: a 6×6×6 cube, then 24 greys.
fn xterm_256(n: u8) -> (u8, u8, u8) {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if n >= 232 {
        let grey = 8 + 10 * (n - 232);
        return (grey, grey, grey);
    }
    let n = n.saturating_sub(16);
    (
        LEVELS[usize::from(n / 36)],
        LEVELS[usize::from(n / 6 % 6)],
        LEVELS[usize::from(n % 6)],
    )
}

/// A key a person pressed, as the browser names it (`KeyboardEvent.key`), and its modifiers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Key<'a> {
    pub key: &'a str,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// The bytes a terminal sends for `key`; `None` for a key it leaves to the browser: a plain
/// character, which arrives as typed text (so a phone's keyboard and input methods work), and
/// Cmd, Super or Ctrl+Shift shortcuts, such as copy and paste.
pub fn key_bytes(key: Key<'_>, modes: Modes) -> Option<Vec<u8>> {
    if key.meta {
        return None;
    }
    let mut chars = key.key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if key.ctrl && key.shift && c.is_ascii_alphabetic() {
            return None;
        }
        if key.ctrl {
            let control = control(c)?;
            return Some(alt(key.alt, vec![control]));
        }
        if key.alt {
            let mut bytes = vec![0x1b];
            bytes.extend(c.to_string().bytes());
            return Some(bytes);
        }
        return None;
    }
    // xterm's modifier parameter: 1, plus 1 for Shift, 2 for Alt and 4 for Ctrl.
    let modifier = 1 + u8::from(key.shift) + 2 * u8::from(key.alt) + 4 * u8::from(key.ctrl);
    let cursor = |end: char| {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{end}").into_bytes()
        } else if modes.application_cursor {
            format!("\x1bO{end}").into_bytes()
        } else {
            format!("\x1b[{end}").into_bytes()
        }
    };
    let tilde = |code: u8| {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    let bytes = match key.key {
        "Enter" => alt(key.alt, b"\r".to_vec()),
        "Backspace" if key.ctrl => alt(key.alt, vec![0x08]),
        "Backspace" => alt(key.alt, vec![0x7f]),
        "Tab" if key.shift => b"\x1b[Z".to_vec(),
        "Tab" => alt(key.alt, b"\t".to_vec()),
        "Escape" => vec![0x1b],
        "ArrowUp" => cursor('A'),
        "ArrowDown" => cursor('B'),
        "ArrowRight" => cursor('C'),
        "ArrowLeft" => cursor('D'),
        "Home" => cursor('H'),
        "End" => cursor('F'),
        "Insert" => tilde(2),
        "Delete" => tilde(3),
        "PageUp" => tilde(5),
        "PageDown" => tilde(6),
        "F1" => b"\x1bOP".to_vec(),
        "F2" => b"\x1bOQ".to_vec(),
        "F3" => b"\x1bOR".to_vec(),
        "F4" => b"\x1bOS".to_vec(),
        "F5" => tilde(15),
        "F6" => tilde(17),
        "F7" => tilde(18),
        "F8" => tilde(19),
        "F9" => tilde(20),
        "F10" => tilde(21),
        "F11" => tilde(23),
        "F12" => tilde(24),
        _ => return None,
    };
    Some(bytes)
}

/// Ctrl with `c`: its control code, as a terminal sends it.
pub fn control(c: char) -> Option<u8> {
    match c {
        'a'..='z' | 'A'..='Z' => Some(c.to_ascii_lowercase() as u8 & 0x1f),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '-' | '7' => Some(0x1f),
        '?' | '8' => Some(0x7f),
        _ => None,
    }
}

fn alt(alt: bool, bytes: Vec<u8>) -> Vec<u8> {
    if alt {
        [&[0x1b][..], &bytes].concat()
    } else {
        bytes
    }
}

/// What pasting `text` sends: its line ends as Enter, bracketed when the shell asked.
pub fn paste_bytes(text: &str, modes: Modes) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if modes.bracketed_paste {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: &str) -> Key<'_> {
        Key {
            key,
            ..Key::default()
        }
    }

    #[test]
    fn rows_are_runs_of_one_style_with_the_cursor_its_own() {
        let mut term = Emulator::new(12, 2);
        term.process(b"\x1b[31mred\x1b[0m \x1b[1;44mbold\x1b[0m");
        let rows = term.rows();
        assert_eq!(rows.len(), 2);
        let row: Vec<(&str, String)> = rows[0]
            .iter()
            .map(|run| (run.text.as_str(), run.style.classes()))
            .collect();
        assert_eq!(
            row,
            [
                ("red", "fg-1".to_owned()),
                (" ", String::new()),
                ("bold", "bg-4 bold".to_owned()),
                (" ", "cursor".to_owned()),
                ("   ", String::new()),
            ]
        );
        assert_eq!(
            rows[1],
            [Run {
                style: Style::PLAIN,
                text: " ".repeat(12)
            }]
        );
    }

    #[test]
    fn inverse_swaps_the_default_colours_and_others_are_rgb() {
        let mut term = Emulator::new(4, 1);
        term.process(b"\x1b[?25l\x1b[7mi\x1b[0m\x1b[38;5;196mr\x1b[38;2;1;2;3mt");
        let runs = &term.rows()[0];
        assert_eq!(runs[0].style.classes(), "fg-bg bg-fg");
        assert_eq!(runs[1].style.fg, Color::Rgb(255, 0, 0));
        assert_eq!(runs[2].style.fg.css().as_deref(), Some("#010203"));
        assert!(!runs.iter().any(|run| run.style.cursor), "the shell hid it");
    }

    #[test]
    fn a_reset_forgets_the_screen_and_a_resize_keeps_it() {
        let mut term = Emulator::new(10, 3);
        term.process(b"hello");
        assert!(term.resize(20, 5));
        assert!(!term.resize(20, 5));
        assert_eq!(term.size(), (20, 5));
        assert_eq!(term.text(), "hello");
        term.reset();
        assert_eq!(term.text(), "");
        assert_eq!(term.size(), (20, 5));
    }

    #[test]
    fn it_scrolls_back_and_to_the_end() {
        let mut term = Emulator::new(10, 2);
        term.process(b"1\r\n2\r\n3\r\n4");
        assert_eq!(term.text(), "3\n4");
        assert!(term.scroll(1));
        assert_eq!(term.text(), "2\n3");
        assert!(term.scroll(100));
        assert_eq!(term.text(), "1\n2");
        assert!(term.scroll_to_end());
        assert!(!term.scroll_to_end());
        assert_eq!(term.text(), "3\n4");
    }

    #[test]
    fn keys_send_what_a_terminal_sends() {
        let modes = Modes::default();
        assert_eq!(key_bytes(press("a"), modes), None, "typed text");
        assert_eq!(key_bytes(press("Enter"), modes), Some(b"\r".to_vec()));
        assert_eq!(key_bytes(press("Backspace"), modes), Some(vec![0x7f]));
        assert_eq!(key_bytes(press("ArrowUp"), modes), Some(b"\x1b[A".to_vec()));
        let app = Modes {
            application_cursor: true,
            ..modes
        };
        assert_eq!(key_bytes(press("ArrowUp"), app), Some(b"\x1bOA".to_vec()));
        let ctrl = |key| Key {
            key,
            ctrl: true,
            ..Key::default()
        };
        assert_eq!(key_bytes(ctrl("c"), modes), Some(vec![3]));
        assert_eq!(key_bytes(ctrl("C"), modes), Some(vec![3]));
        assert_eq!(key_bytes(ctrl("["), modes), Some(vec![0x1b]));
        assert_eq!(
            key_bytes(ctrl("ArrowLeft"), modes),
            Some(b"\x1b[1;5D".to_vec())
        );
        let alt_b = Key {
            key: "b",
            alt: true,
            ..Key::default()
        };
        assert_eq!(key_bytes(alt_b, modes), Some(b"\x1bb".to_vec()));
        let shift_tab = Key {
            key: "Tab",
            shift: true,
            ..Key::default()
        };
        assert_eq!(key_bytes(shift_tab, modes), Some(b"\x1b[Z".to_vec()));
        assert_eq!(key_bytes(press("Delete"), modes), Some(b"\x1b[3~".to_vec()));
        let copy = Key {
            key: "c",
            meta: true,
            ..Key::default()
        };
        assert_eq!(key_bytes(copy, modes), None, "the browser copies");
        let paste = Key {
            key: "V",
            ctrl: true,
            shift: true,
            ..Key::default()
        };
        assert_eq!(key_bytes(paste, modes), None, "the browser pastes");
        assert_eq!(key_bytes(press("Shift"), modes), None);
    }

    #[test]
    fn a_paste_sends_enter_for_line_ends_bracketed_when_asked() {
        let modes = Modes::default();
        assert_eq!(paste_bytes("a\nb\r\nc", modes), b"a\rb\rc");
        let bracketed = Modes {
            bracketed_paste: true,
            ..modes
        };
        assert_eq!(paste_bytes("ls", bracketed), b"\x1b[200~ls\x1b[201~");
    }
}
