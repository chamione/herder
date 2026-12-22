//! Keyboard shortcuts, as the Mac app's (`Shortcuts.swift`) and the Linux app's: every
//! shortcut the window has, by group, each with its key as bound now; the cheat sheet that
//! shows them all, and Shortcut settings, where each is rebound, cleared or reset.
//!
//! A browser keeps its own shortcuts (new tab, reload, the tab by number, the address bar), and
//! a page can't take most of them. So the web app's keys are single keys, as many web apps'
//! are, which act while no text field has the focus: `N` for a new session, `?` for the cheat
//! sheet, `1`–`4` for the pages. A key the browser owns ([`browser_owns`]) is refused when
//! rebinding. The keys bound are kept in the browser's `localStorage`, as JSON by the Mac's
//! names, an empty key for one cleared.

use std::collections::HashMap;
use std::fmt;

/// Every shortcut over the window that can be rebound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shortcut {
    NewSession,
    Reconnect,
    CheatSheet,
    Settings,
    Board,
    Machines,
    Integrations,
    Skills,
}

/// The groups the settings and the cheat sheet show them in, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    General,
    Go,
}

impl Group {
    pub const ALL: [Group; 2] = [Group::General, Group::Go];

    pub fn title(self) -> &'static str {
        match self {
            Group::General => "General",
            Group::Go => "Go",
        }
    }

    pub fn shortcuts(self) -> impl Iterator<Item = Shortcut> {
        Shortcut::ALL
            .into_iter()
            .filter(move |shortcut| shortcut.group() == self)
    }
}

impl Shortcut {
    pub const ALL: [Shortcut; 8] = [
        Shortcut::NewSession,
        Shortcut::Reconnect,
        Shortcut::CheatSheet,
        Shortcut::Settings,
        Shortcut::Board,
        Shortcut::Machines,
        Shortcut::Integrations,
        Shortcut::Skills,
    ];

    pub fn group(self) -> Group {
        match self {
            Shortcut::NewSession
            | Shortcut::Reconnect
            | Shortcut::CheatSheet
            | Shortcut::Settings => Group::General,
            Shortcut::Board | Shortcut::Machines | Shortcut::Integrations | Shortcut::Skills => {
                Group::Go
            }
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Shortcut::NewSession => "New session",
            Shortcut::Reconnect => "Reconnect",
            Shortcut::CheatSheet => "Keyboard shortcuts",
            Shortcut::Settings => "Shortcut settings",
            Shortcut::Board => "Board",
            Shortcut::Machines => "Machines",
            Shortcut::Integrations => "Integrations",
            Shortcut::Skills => "Skills",
        }
    }

    /// Its name in the saved JSON: the Mac's where the Mac has it.
    pub fn id(self) -> &'static str {
        match self {
            Shortcut::NewSession => "newSession",
            Shortcut::Reconnect => "reconnect",
            Shortcut::CheatSheet => "cheatSheet",
            Shortcut::Settings => "settings",
            Shortcut::Board => "board",
            Shortcut::Machines => "machines",
            Shortcut::Integrations => "integrations",
            Shortcut::Skills => "skills",
        }
    }

    /// Its key until rebound.
    pub fn default_key(self) -> Key {
        let key = match self {
            Shortcut::NewSession => "N",
            Shortcut::Reconnect => "R",
            Shortcut::CheatSheet => "?",
            Shortcut::Settings => ",",
            Shortcut::Board => "1",
            Shortcut::Machines => "2",
            Shortcut::Integrations => "3",
            Shortcut::Skills => "4",
        };
        Key::plain(key)
    }
}

/// Keys that are not commands and stay as they are: typing in the composer. The settings and
/// the cheat sheet list them with the rest.
pub const COMPOSER: [(&str, &str); 2] = [("Send", "Enter"), ("New line", "Shift+Enter")];

/// A key with its modifiers, as a `keydown` reports it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// ⌘ on a Mac, the Windows key elsewhere.
    pub meta: bool,
    /// `KeyboardEvent.key`, a letter in upper case: `N`, `?`, `1`, `Enter`, `F2`.
    pub key: String,
}

impl Key {
    /// `key` with no modifier.
    pub fn plain(key: &str) -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            meta: false,
            key: key.to_owned(),
        }
    }

    /// The key a `keydown` with `key` and these modifiers is; `None` for a modifier alone.
    /// Shift is part of a symbol (`?` is Shift+/), so it counts only with a letter or a named
    /// key.
    pub fn of(key: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> Option<Self> {
        if matches!(
            key,
            "Control"
                | "Alt"
                | "Shift"
                | "Meta"
                | "AltGraph"
                | "CapsLock"
                | "Dead"
                | "Unidentified"
        ) || key.is_empty()
        {
            return None;
        }
        let one = key.chars().count() == 1;
        let letter = one && key.chars().all(char::is_alphabetic);
        let key = if letter {
            key.to_uppercase()
        } else if key == " " {
            "Space".to_owned()
        } else {
            key.to_owned()
        };
        Some(Self {
            ctrl,
            alt,
            shift: shift && (letter || !one),
            meta,
            key,
        })
    }

    /// Whether this is a plain key or Shift with one: those act only while no text field has
    /// the focus, where they would type.
    pub fn types(&self) -> bool {
        !self.ctrl && !self.alt && !self.meta
    }

    /// Parses what [`Key`]'s `Display` writes: `Ctrl+Shift+K`, `?`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut key = Self::plain("");
        let mut parts: Vec<&str> = text.split('+').collect();
        // "Ctrl++" ends in the key "+".
        let last = if text.ends_with("++") || text == "+" {
            parts.retain(|part| !part.is_empty());
            "+"
        } else {
            parts.pop()?
        };
        for part in parts {
            match part {
                "Ctrl" => key.ctrl = true,
                "Alt" => key.alt = true,
                "Shift" => key.shift = true,
                "Meta" => key.meta = true,
                _ => return None,
            }
        }
        Self::of(last, key.ctrl, key.alt, key.shift, key.meta)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
            (self.meta, "Meta+"),
        ] {
            if on {
                f.write_str(name)?;
            }
        }
        f.write_str(&self.key)
    }
}

/// Whether the browser keeps `key` for itself, or the page can't use it well: Ctrl or ⌘ with
/// a letter, digit or Tab (new tab, close, reload, the tab by number, the address bar), the
/// function keys browsers use, and the keys that move the focus or the page.
pub fn browser_owns(key: &Key) -> Option<&'static str> {
    let one = key.key.chars().count() == 1;
    if (key.ctrl || key.meta) && (one || key.key == "Tab") {
        return Some("The browser keeps Ctrl and ⌘ with a letter, digit or symbol for itself.");
    }
    if matches!(
        key.key.as_str(),
        "F1" | "F3" | "F5" | "F6" | "F7" | "F11" | "F12"
    ) {
        return Some("The browser keeps that function key for itself.");
    }
    if key.alt && one {
        return Some("Alt with a key types a character on a Mac and opens menus elsewhere.");
    }
    if key.types()
        && matches!(
            key.key.as_str(),
            "Tab"
                | "Enter"
                | "Escape"
                | "Space"
                | "Backspace"
                | "ArrowUp"
                | "ArrowDown"
                | "ArrowLeft"
                | "ArrowRight"
                | "PageUp"
                | "PageDown"
                | "Home"
                | "End"
        )
    {
        return Some("That key moves the focus or the page.");
    }
    None
}

/// The keys every shortcut has now: the person's own, else the defaults. One cleared has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    keys: HashMap<Shortcut, Option<Key>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::load(None)
    }
}

impl Keymap {
    /// The keys kept in `saved`, as [`Keymap::save`] wrote them, the defaults for any not
    /// kept there or not read.
    pub fn load(saved: Option<&str>) -> Self {
        let saved: HashMap<String, String> = saved
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default();
        let keys = Shortcut::ALL
            .into_iter()
            .map(|shortcut| {
                let key = match saved.get(shortcut.id()) {
                    Some(key) if key.is_empty() => None,
                    Some(key) => Some(Key::parse(key).unwrap_or_else(|| shortcut.default_key())),
                    None => Some(shortcut.default_key()),
                };
                (shortcut, key)
            })
            .collect();
        Self { keys }
    }

    /// The keys as JSON, for [`Keymap::load`]: only those that are not the default.
    pub fn save(&self) -> String {
        let changed: HashMap<&str, String> = Shortcut::ALL
            .into_iter()
            .filter(|shortcut| !self.is_default(*shortcut))
            .map(|shortcut| {
                let key = self.key(shortcut).map(Key::to_string).unwrap_or_default();
                (shortcut.id(), key)
            })
            .collect();
        serde_json::to_string(&changed).unwrap_or_default()
    }

    pub fn key(&self, shortcut: Shortcut) -> Option<&Key> {
        self.keys.get(&shortcut).and_then(Option::as_ref)
    }

    /// `N`, `Shift+R`, or `None` when it has no key.
    pub fn label(&self, shortcut: Shortcut) -> Option<String> {
        self.key(shortcut).map(Key::to_string)
    }

    pub fn is_default(&self, shortcut: Shortcut) -> bool {
        self.key(shortcut) == Some(&shortcut.default_key())
    }

    pub fn all_default(&self) -> bool {
        Shortcut::ALL
            .into_iter()
            .all(|shortcut| self.is_default(shortcut))
    }

    /// The shortcut `key` activates, when any.
    pub fn matching(&self, key: &Key) -> Option<Shortcut> {
        Shortcut::ALL
            .into_iter()
            .find(|shortcut| self.key(*shortcut) == Some(key))
    }

    /// Binds `key` to `shortcut`, or clears it with `None`. A key the browser keeps, or that
    /// another shortcut has, is refused, saying why.
    pub fn set(&mut self, shortcut: Shortcut, key: Option<Key>) -> Result<(), String> {
        if let Some(key) = &key {
            if let Some(why) = browser_owns(key) {
                return Err(format!("{key} can’t be used. {why}"));
            }
            if let Some(other) = self.matching(key).filter(|other| *other != shortcut) {
                return Err(format!("{key} is already {}.", other.title()));
            }
        }
        self.keys.insert(shortcut, key);
        Ok(())
    }

    /// Puts `shortcut` back on its default key, taking it from another shortcut that has it.
    pub fn reset(&mut self, shortcut: Shortcut) {
        let key = shortcut.default_key();
        if let Some(other) = self.matching(&key).filter(|other| *other != shortcut) {
            self.keys.insert(other, None);
        }
        self.keys.insert(shortcut, Some(key));
    }

    /// Puts every shortcut back on its default key.
    pub fn reset_all(&mut self) {
        *self = Self::load(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_reads_back_as_written() {
        for text in ["N", "?", "Ctrl+Shift+K", "Alt+F2", "Shift+Enter", "Ctrl++"] {
            assert_eq!(Key::parse(text).unwrap().to_string(), text);
        }
        assert_eq!(Key::parse("Hyper+N"), None);
    }

    #[test]
    fn shift_counts_only_with_letters_and_named_keys() {
        let question = Key::of("?", false, false, true, false).unwrap();
        assert_eq!(question, Key::plain("?"));
        let shifted = Key::of("r", false, false, true, false).unwrap();
        assert_eq!(shifted.to_string(), "Shift+R");
        assert_eq!(Key::of("Shift", false, false, true, false), None);
        assert_eq!(
            Key::of("n", false, false, false, false),
            Some(Key::plain("N"))
        );
    }

    #[test]
    fn the_defaults_take_no_browser_key_and_no_two_are_the_same() {
        let keymap = Keymap::default();
        for shortcut in Shortcut::ALL {
            let key = keymap.key(shortcut).unwrap();
            assert_eq!(browser_owns(key), None, "{shortcut:?}");
            assert_eq!(keymap.matching(key), Some(shortcut));
        }
        assert!(keymap.all_default());
    }

    #[test]
    fn rebinding_refuses_the_browsers_keys_and_another_shortcuts() {
        let mut keymap = Keymap::default();
        let reload = Key::parse("Ctrl+R").unwrap();
        let refused = keymap.set(Shortcut::Reconnect, Some(reload)).unwrap_err();
        assert!(refused.contains("browser"), "{refused}");
        let taken = keymap
            .set(Shortcut::Reconnect, Some(Key::plain("N")))
            .unwrap_err();
        assert_eq!(taken, "N is already New session.");
        keymap
            .set(Shortcut::Reconnect, Some(Key::parse("Shift+R").unwrap()))
            .unwrap();
        assert_eq!(keymap.label(Shortcut::Reconnect).unwrap(), "Shift+R");
        assert!(!keymap.all_default());
    }

    #[test]
    fn the_keys_are_saved_and_loaded_with_a_cleared_one() {
        let mut keymap = Keymap::default();
        keymap.set(Shortcut::Skills, None).unwrap();
        keymap.set(Shortcut::Board, Some(Key::plain("B"))).unwrap();
        let saved = keymap.save();
        let loaded = Keymap::load(Some(&saved));
        assert_eq!(loaded, keymap);
        assert_eq!(loaded.key(Shortcut::Skills), None);
        assert_eq!(loaded.label(Shortcut::Board).unwrap(), "B");
        assert_eq!(Keymap::load(Some("not json")), Keymap::default());
    }

    #[test]
    fn resetting_takes_the_key_back_from_the_shortcut_that_has_it() {
        let mut keymap = Keymap::default();
        keymap.set(Shortcut::Board, None).unwrap();
        keymap.set(Shortcut::Skills, Some(Key::plain("1"))).unwrap();
        keymap.reset(Shortcut::Board);
        assert_eq!(keymap.label(Shortcut::Board).unwrap(), "1");
        assert_eq!(keymap.key(Shortcut::Skills), None);
        keymap.reset_all();
        assert!(keymap.all_default());
    }
}
