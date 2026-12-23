//! The window's keyboard shortcuts: the keys as bound now, kept in `localStorage`; the cheat
//! sheet that lists them all; Shortcut settings, where each is rebound, cleared or reset; and
//! the listener that acts on them while no text field has the focus ([`crate::shortcuts`]).

use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::sheet::Sheet;
use crate::shortcuts::{COMPOSER, Group, Key, Keymap, Shortcut};

/// Where the browser keeps the keys.
const STORAGE_KEY: &str = "herder.shortcuts";

/// The keys, and whether a key is being recorded for one: then no shortcut acts.
#[derive(Clone, Copy)]
pub struct Shortcuts {
    pub keymap: RwSignal<Keymap>,
    recording: RwSignal<Option<Shortcut>>,
}

impl Shortcuts {
    /// The keys the browser keeps, the defaults for any it does not.
    pub fn load() -> Self {
        let saved = storage().and_then(|s| s.get_item(STORAGE_KEY).ok().flatten());
        Self {
            keymap: RwSignal::new(Keymap::load(saved.as_deref())),
            recording: RwSignal::new(None),
        }
    }

    /// Changes the keys with `change`, then keeps them.
    fn change<T>(&self, change: impl FnOnce(&mut Keymap) -> T) -> T {
        let mut keymap = self.keymap.get_untracked();
        let out = change(&mut keymap);
        if let Some(storage) = storage() {
            // A browser that keeps nothing (private mode, full) keeps them for this page only.
            let _ = storage.set_item(STORAGE_KEY, &keymap.save());
        }
        self.keymap.set(keymap);
        out
    }

    /// Runs `act` with the shortcut each key pressed in the window activates while `shell` is
    /// on the page, unless a text field has the focus and the key would type there, or a key
    /// is being recorded.
    pub fn listen(self, shell: NodeRef<leptos::html::Div>, act: Callback<Shortcut>) {
        let handle = window_event_listener(leptos::ev::keydown, move |ev| {
            if self.recording.get_untracked().is_some() || ev.default_prevented() || ev.repeat() {
                return;
            }
            // An app taken off the page, but not yet cleaned up, leaves the keys to the one
            // that is on it.
            if !shell
                .get_untracked()
                .is_some_and(|shell| shell.is_connected())
            {
                return;
            }
            let Some(key) = Key::of(
                &ev.key(),
                ev.ctrl_key(),
                ev.alt_key(),
                ev.shift_key(),
                ev.meta_key(),
            ) else {
                return;
            };
            if key.types() && typing(&ev) {
                return;
            }
            if let Some(shortcut) = self.keymap.with_untracked(|keymap| keymap.matching(&key)) {
                ev.prevent_default();
                act.run(shortcut);
            }
        });
        on_cleanup(move || handle.remove());
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// Whether the key goes to a text field, a select or an editable element.
fn typing(ev: &web_sys::KeyboardEvent) -> bool {
    let Some(element) = ev
        .target()
        .and_then(|target| target.dyn_into::<web_sys::HtmlElement>().ok())
    else {
        return false;
    };
    matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
        || element.is_content_editable()
}

/// A key, as a keycap; "None" for no key.
#[component]
fn Keycap(label: Option<String>) -> impl IntoView {
    match label {
        Some(label) => view! { <kbd>{label}</kbd> }.into_any(),
        None => view! { <span class="secondary-text">"None"</span> }.into_any(),
    }
}

/// Every shortcut with its key, by group, then the composer's keys.
// screen: cheat-sheet
#[component]
pub fn CheatSheet(
    shortcuts: Shortcuts,
    close: Callback<()>,
    customize: Callback<()>,
) -> impl IntoView {
    let groups = move || {
        let keymap = shortcuts.keymap.get();
        Group::ALL
            .into_iter()
            .map(|group| {
                let rows = group
                    .shortcuts()
                    .map(|shortcut| {
                        view! {
                            <li class="list-row" data-shortcut=shortcut.id()>
                                <span class="list-row-title">{shortcut.title()}</span>
                                <Keycap label=keymap.label(shortcut) />
                            </li>
                        }
                    })
                    .collect_view();
                view! {
                    <section class="group">
                        <h3 class="group-title">{group.title()}</h3>
                        <ul class="list">{rows}</ul>
                    </section>
                }
            })
            .collect_view()
    };
    let composer = COMPOSER
        .iter()
        .map(|(what, key)| {
            view! {
                <li class="list-row">
                    <span class="list-row-title">{*what}</span>
                    <kbd>{*key}</kbd>
                </li>
            }
        })
        .collect_view();
    view! {
        <Sheet title=Signal::stored("Keyboard shortcuts".to_owned()) close=close kind="cheat-sheet">
            <p class="footnote">"Single keys act when you are not typing in a field."</p>
            {groups}
            <section class="group">
                <h3 class="group-title">"Composer"</h3>
                <ul class="list">{composer}</ul>
            </section>
            <div class="actions">
                <button class="secondary" data-action="customize-shortcuts" on:click=move |_| customize.run(())>
                    "Customize…"
                </button>
            </div>
        </Sheet>
    }
}

/// Every shortcut, by group, each with its key: pressed, a key button records the next key; a
/// key the browser keeps or another shortcut has is refused, saying why. Each can be cleared or
/// reset, and all reset at once.
// screen: shortcut-settings
#[component]
pub fn ShortcutSettings(shortcuts: Shortcuts) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let record = move |shortcut: Shortcut, ev: web_sys::KeyboardEvent| {
        if shortcuts.recording.get_untracked() != Some(shortcut) {
            return;
        }
        ev.prevent_default();
        ev.stop_propagation();
        let key = ev.key();
        if key == "Escape" {
            shortcuts.recording.set(None);
            return;
        }
        let picked = if key == "Backspace" || key == "Delete" {
            None
        } else {
            match Key::of(
                &key,
                ev.ctrl_key(),
                ev.alt_key(),
                ev.shift_key(),
                ev.meta_key(),
            ) {
                Some(key) => Some(key),
                // A modifier alone: wait for the key.
                None => return,
            }
        };
        match shortcuts.change(|keymap| keymap.set(shortcut, picked)) {
            Ok(()) => error.set(None),
            Err(why) => error.set(Some(why)),
        }
        shortcuts.recording.set(None);
    };
    let groups = move || {
        let keymap = shortcuts.keymap.get();
        Group::ALL
            .into_iter()
            .map(|group| {
                let rows = group
                    .shortcuts()
                    .map(|shortcut| {
                        let recording = move || shortcuts.recording.get() == Some(shortcut);
                        let label = keymap.label(shortcut);
                        let is_default = keymap.is_default(shortcut);
                        view! {
                            <li class="list-row" data-shortcut=shortcut.id()>
                                <span class="list-row-title">{shortcut.title()}</span>
                                <button
                                    class="keycap-button"
                                    class:recording=recording
                                    data-action="record"
                                    aria-label=format!("Key for {}", shortcut.title())
                                    on:click=move |_| shortcuts.recording.set(Some(shortcut))
                                    on:keydown=move |ev| record(shortcut, ev)
                                    on:blur=move |_| {
                                        if shortcuts.recording.get_untracked() == Some(shortcut) {
                                            shortcuts.recording.set(None);
                                        }
                                    }
                                >
                                    {move || if recording() {
                                        view! { <span class="secondary-text">"Press a key…"</span> }.into_any()
                                    } else {
                                        view! { <Keycap label=label.clone() /> }.into_any()
                                    }}
                                </button>
                                <button
                                    class="link"
                                    data-action="reset"
                                    disabled=is_default
                                    on:click=move |_| {
                                        shortcuts.change(|keymap| keymap.reset(shortcut));
                                        error.set(None);
                                    }
                                >
                                    "Reset"
                                </button>
                            </li>
                        }
                    })
                    .collect_view();
                view! {
                    <section class="group">
                        <h2 class="group-title">{group.title()}</h2>
                        <ul class="list">{rows}</ul>
                    </section>
                }
            })
            .collect_view()
    };
    let composer = COMPOSER
        .iter()
        .map(|(what, key)| {
            view! {
                <li class="list-row">
                    <span class="list-row-title">{*what}</span>
                    <kbd>{*key}</kbd>
                </li>
            }
        })
        .collect_view();
    view! {
        <div class="shortcut-settings">
            <p class="lead">
                "Click a key, then press the new one. Backspace clears it; Escape keeps it. Single keys act when you are not typing in a field; the browser keeps Ctrl and ⌘ with a letter for itself."
            </p>
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
            {groups}
            <section class="group">
                <h2 class="group-title">"Composer"</h2>
                <ul class="list">{composer}</ul>
            </section>
            <div class="actions">
                <button
                    class="secondary"
                    data-action="reset-all"
                    disabled=move || shortcuts.keymap.with(Keymap::all_default)
                    on:click=move |_| {
                        shortcuts.change(Keymap::reset_all);
                        error.set(None);
                    }
                >
                    "Reset all"
                </button>
            </div>
        </div>
    }
}
