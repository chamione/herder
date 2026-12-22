//! A shell in a session's worktree, for the machine's owners only (AGENTS.md): the session
//! view shows it in place of the transcript, as the Mac's does. It attaches to the session's
//! open shell, or opens one, and streams it through the client core's terminal stream; leaving
//! it detaches, and the shell keeps running on the machine.
//!
//! [`term::Emulator`] keeps the screen; this draws its rows as spans, a row again only when it
//! changed. Keys go to a hidden text field, so a phone's keyboard and input methods work: named
//! keys and Ctrl or Alt shortcuts as a terminal sends them, typed text as it is. A narrow
//! window adds a bar of the keys a phone lacks.

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures_util::future::{AbortHandle, Abortable, Either, select};
use futures_util::{FutureExt as _, StreamExt as _};
use herder_client_core::{Client, TerminalEvent, TerminalStream};
use herder_protocol::{HostId, SessionId, TerminalPurpose};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, HtmlElement};

use crate::app::Ctx;
use crate::term::{self, Emulator, Key, Modes, Run};

/// Where the shell stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Connecting,
    Attached,
    /// The shell exited, with its status when known.
    Exited(Option<i32>),
    Failed(String),
}

/// What the page asks of the running terminal.
enum Command {
    /// Bytes for the shell's input.
    Input(Vec<u8>),
    /// The pane changed size: fit the screen to it.
    Fit,
    /// Scroll the view this many lines back (negative: forward).
    Scroll(i32),
}

/// The session's shell on `host`.
// screen: terminal
#[component]
pub fn TerminalPane(ctx: Ctx, host: HostId, session_id: SessionId) -> impl IntoView {
    let state = RwSignal::new(State::Connecting);
    let modes = RwSignal::new(Modes::default());
    // The key bar's Ctrl, held for the next key.
    let ctrl = RwSignal::new(false);
    // Bumped by New shell, once the last one exited.
    let shell = RwSignal::new(0_u32);
    let commands = StoredValue::new(None::<UnboundedSender<Command>>);
    let running = StoredValue::new(None::<AbortHandle>);
    let screen = NodeRef::<leptos::html::Div>::new();
    let rows = NodeRef::<leptos::html::Div>::new();
    let probe = NodeRef::<leptos::html::Span>::new();
    let input = NodeRef::<leptos::html::Textarea>::new();

    let send = move |command: Command| {
        commands.with_value(|commands| {
            if let Some(commands) = commands {
                let _ = commands.unbounded_send(command);
            }
        });
    };
    let focus = move || {
        if let Some(input) = input.get_untracked() {
            let _ = input.focus();
        }
    };

    Effect::new(move |_| {
        shell.track();
        let (Some(screen), Some(rows), Some(probe)) = (screen.get(), rows.get(), probe.get())
        else {
            return;
        };
        let (tx, rx) = unbounded();
        commands.set_value(Some(tx.clone()));
        // The session's open shell, if it has one: what the machine last listed.
        let open = ctx.machines.with_untracked(|machines| {
            machines
                .iter()
                .find(|machine| machine.host_id == host)
                .and_then(|machine| {
                    machine.terminals.iter().find(|terminal| {
                        matches!(&terminal.purpose,
                            TerminalPurpose::Shell { session_id: of } if *of == session_id)
                    })
                })
                .map(|terminal| terminal.terminal_id.clone())
        });
        let view = View {
            screen: screen.into(),
            rows: rows.into(),
            probe: probe.into(),
            drawn: Vec::new(),
        };
        let shell = Shell {
            client: ctx.client.clone(),
            host: host.clone(),
            session_id: session_id.clone(),
            open,
        };
        let (abort, registration) = AbortHandle::new_pair();
        running.update_value(|running| {
            if let Some(previous) = running.replace(abort) {
                previous.abort();
            }
        });
        state.set(State::Connecting);
        spawn_local(Abortable::new(run(shell, view, tx, rx, state, modes), registration).map(drop));
        focus();
    });
    on_cleanup(move || {
        running.update_value(|running| {
            if let Some(running) = running.take() {
                running.abort();
            }
        });
    });

    let on_keydown = move |ev: web_sys::KeyboardEvent| {
        if ev.is_composing() {
            return;
        }
        let held = ctrl.get_untracked();
        let name = ev.key();
        let key = Key {
            key: &name,
            ctrl: ev.ctrl_key() || held,
            alt: ev.alt_key(),
            shift: ev.shift_key(),
            meta: ev.meta_key(),
        };
        if let Some(bytes) = term::key_bytes(key, modes.get_untracked()) {
            ev.prevent_default();
            ctrl.set(false);
            send(Command::Input(bytes));
        }
    };
    // Typed text, once the browser and any input method are done with it.
    let typed = move || {
        let Some(field) = input.get_untracked() else {
            return;
        };
        let text = field.value();
        field.set_value("");
        if text.is_empty() {
            return;
        }
        let mut chars = text.chars();
        let bytes = match (chars.next(), chars.next(), ctrl.get_untracked()) {
            (Some(c), None, true) => {
                term::control(c).map_or_else(|| text.into_bytes(), |b| vec![b])
            }
            _ => text.replace('\n', "\r").into_bytes(),
        };
        ctrl.set(false);
        send(Command::Input(bytes));
    };
    let on_input = move |ev: web_sys::Event| {
        let composing = ev
            .dyn_ref::<web_sys::InputEvent>()
            .is_some_and(web_sys::InputEvent::is_composing);
        if !composing {
            typed();
        }
    };
    let on_paste = move |ev: web_sys::ClipboardEvent| {
        let Some(text) = ev
            .clipboard_data()
            .and_then(|data| data.get_data("text").ok())
        else {
            return;
        };
        ev.prevent_default();
        send(Command::Input(term::paste_bytes(
            &text,
            modes.get_untracked(),
        )));
    };
    let on_wheel = move |ev: web_sys::WheelEvent| {
        let lines = (-ev.delta_y() / 16.0).round() as i32;
        if lines != 0 {
            ev.prevent_default();
            send(Command::Scroll(lines));
        }
    };
    // A key of the key bar.
    let bar_key = move |name: &'static str| {
        move |_| {
            let key = Key {
                key: name,
                ..Key::default()
            };
            if let Some(bytes) = term::key_bytes(key, modes.get_untracked()) {
                send(Command::Input(bytes));
            }
            focus();
        }
    };

    let notice = move || {
        match state.get() {
        State::Connecting => Some(view! {
            <p class="terminal-notice"><span class="spinner" aria-hidden="true"></span>"Opening a shell…"</p>
        }
        .into_any()),
        State::Attached => None,
        State::Exited(code) => Some(view! {
            <div class="terminal-notice">
                <p>{match code {
                    Some(code) => format!("The shell exited with status {code}."),
                    None => "The shell exited.".to_owned(),
                }}</p>
                <button class="secondary" data-action="new-shell" on:click=move |_| shell.update(|n| *n += 1)>
                    "New shell"
                </button>
            </div>
        }
        .into_any()),
        State::Failed(why) => Some(view! { <p class="terminal-notice error">{why}</p> }.into_any()),
    }
    };
    let state_name = move || match state.get() {
        State::Connecting => "connecting",
        State::Attached => "attached",
        State::Exited(_) => "exited",
        State::Failed(_) => "failed",
    };

    view! {
        <div class="terminal" data-state=state_name>
            <div class="terminal-screen" node_ref=screen on:wheel=on_wheel on:click=move |_| focus()>
                <span class="terminal-probe" node_ref=probe aria-hidden="true">"WWWWWWWWWW"</span>
                <div class="terminal-rows" node_ref=rows role="log" aria-live="off"></div>
                <textarea
                    class="terminal-input"
                    node_ref=input
                    aria-label="Terminal input"
                    autocapitalize="off"
                    autocomplete="off"
                    spellcheck="false"
                    on:keydown=on_keydown
                    on:input=on_input
                    on:compositionend=move |_| typed()
                    on:paste=on_paste
                ></textarea>
                {notice}
            </div>
            <div class="terminal-keys" role="toolbar" aria-label="Keys">
                <button data-key="Escape" on:click=bar_key("Escape")>"Esc"</button>
                <button data-key="Tab" on:click=bar_key("Tab")>"Tab"</button>
                <button
                    data-key="Control"
                    aria-pressed=move || ctrl.get().to_string()
                    class:held=move || ctrl.get()
                    on:click=move |_| {
                        ctrl.update(|held| *held = !*held);
                        focus();
                    }
                >
                    "Ctrl"
                </button>
                <button data-key="ArrowLeft" aria-label="Left" on:click=bar_key("ArrowLeft")>"←"</button>
                <button data-key="ArrowUp" aria-label="Up" on:click=bar_key("ArrowUp")>"↑"</button>
                <button data-key="ArrowDown" aria-label="Down" on:click=bar_key("ArrowDown")>"↓"</button>
                <button data-key="ArrowRight" aria-label="Right" on:click=bar_key("ArrowRight")>"→"</button>
            </div>
        </div>
    }
}

/// Which shell to stream.
struct Shell {
    client: Client,
    host: HostId,
    session_id: SessionId,
    /// The session's open shell, to attach to; `None` opens a new one.
    open: Option<herder_protocol::TerminalId>,
}

impl Shell {
    async fn stream(&self, cols: u16, rows: u16) -> Result<TerminalStream, String> {
        let stream = match &self.open {
            Some(terminal_id) => {
                self.client
                    .attach_terminal(self.host.clone(), terminal_id.clone())
                    .await
            }
            None => {
                self.client
                    .open_terminal(self.host.clone(), self.session_id.clone(), cols, rows)
                    .await
            }
        };
        stream.map_err(|err| err.to_string())
    }
}

/// Streams the shell into the screen, and the page's commands into it, until it exits or the
/// pane goes; dropping the stream then detaches.
async fn run(
    shell: Shell,
    mut view: View,
    tx: UnboundedSender<Command>,
    mut commands: UnboundedReceiver<Command>,
    state: RwSignal<State>,
    modes: RwSignal<Modes>,
) {
    let (cols, rows) = view.fit();
    let mut term = Emulator::new(cols, rows);
    view.draw(&term);
    let _observer = Observer::new(&view.screen, tx);
    let stream = match shell.stream(cols, rows).await {
        Ok(stream) => stream,
        Err(why) => return state.set(State::Failed(why)),
    };
    // Its size now, which an attached shell does not know, or which changed while it opened.
    let (cols, rows) = term.size();
    stream.resize(cols, rows);
    state.set(State::Attached);
    loop {
        match select(Box::pin(stream.next()), commands.next()).await {
            Either::Left((Some(event), _)) => {
                apply(&mut term, &state, event);
                // Whatever else came already, before drawing once.
                while let Some(Some(event)) = stream.next().now_or_never() {
                    apply(&mut term, &state, event);
                }
            }
            Either::Left((None, _)) | Either::Right((None, _)) => break,
            Either::Right((Some(command), _)) => match command {
                Command::Input(bytes) => {
                    if !matches!(state.get_untracked(), State::Attached) {
                        continue;
                    }
                    term.scroll_to_end();
                    stream.input(bytes);
                }
                Command::Fit => {
                    let (cols, rows) = view.fit();
                    if term.resize(cols, rows) {
                        stream.resize(cols, rows);
                    }
                }
                Command::Scroll(lines) => {
                    term.scroll(lines);
                }
            },
        }
        if modes.get_untracked() != term.modes() {
            modes.set(term.modes());
        }
        view.draw(&term);
    }
}

fn apply(term: &mut Emulator, state: &RwSignal<State>, event: TerminalEvent) {
    match event {
        TerminalEvent::Output { data } => term.process(&data),
        TerminalEvent::Reattached => term.reset(),
        TerminalEvent::Closed { exit_code } => state.set(State::Exited(exit_code)),
    }
}

/// The screen in the page: its rows as last drawn.
struct View {
    screen: HtmlElement,
    rows: HtmlElement,
    /// Ten cells of text, whose size gives a cell's.
    probe: HtmlElement,
    drawn: Vec<(Element, Vec<Run>)>,
}

impl View {
    /// The columns and rows that fit the screen.
    fn fit(&self) -> (u16, u16) {
        let cell = self.probe.get_bounding_client_rect();
        let (width, height) = (cell.width() / 10.0, cell.height());
        if width <= 0.0 || height <= 0.0 {
            return (80, 24);
        }
        let cols = (f64::from(self.rows.client_width()) / width).floor();
        let rows = (f64::from(self.rows.client_height()) / height).floor();
        let (cols, rows) = (
            cols.clamp(2.0, 1000.0) as u16,
            rows.clamp(1.0, 500.0) as u16,
        );
        // What the screen fits, for whoever inspects the page.
        let _ = self
            .screen
            .set_attribute("data-size", &format!("{cols}x{rows}"));
        (cols, rows)
    }

    /// Draws `term`, each row only when it changed.
    fn draw(&mut self, term: &Emulator) {
        let Some(document) = self.screen.owner_document() else {
            return;
        };
        let rows = term.rows();
        while self.drawn.len() > rows.len() {
            if let Some((row, _)) = self.drawn.pop() {
                row.remove();
            }
        }
        for (at, runs) in rows.into_iter().enumerate() {
            if self.drawn.get(at).is_some_and(|(_, drawn)| *drawn == runs) {
                continue;
            }
            if at == self.drawn.len() {
                let Ok(row) = document.create_element("div") else {
                    return;
                };
                row.set_class_name("terminal-row");
                let _ = self.rows.append_child(&row);
                self.drawn.push((row, Vec::new()));
            }
            let (row, drawn) = &mut self.drawn[at];
            row.set_text_content(None);
            for run in &runs {
                let _ = row.append_child(&span(&document, run));
            }
            *drawn = runs;
        }
    }
}

/// A run of text as the page shows it: its palette colours as classes, other colours through
/// the CSSOM, which the page's Content-Security-Policy allows where it forbids inline styles.
fn span(document: &web_sys::Document, run: &Run) -> web_sys::Node {
    let classes = run.style.classes();
    let (fg, bg) = (run.style.fg.css(), run.style.bg.css());
    if classes.is_empty() && fg.is_none() && bg.is_none() {
        return document.create_text_node(&run.text).into();
    }
    let Ok(span) = document.create_element("span") else {
        return document.create_text_node(&run.text).into();
    };
    span.set_class_name(&classes);
    span.set_text_content(Some(&run.text));
    if let Some(span) = span.dyn_ref::<HtmlElement>() {
        let style = span.style();
        if let Some(fg) = fg {
            let _ = style.set_property("color", &fg);
        }
        if let Some(bg) = bg {
            let _ = style.set_property("background-color", &bg);
        }
    }
    span.into()
}

/// Tells the terminal whenever the screen changes size, while it lives.
struct Observer {
    observer: Option<web_sys::ResizeObserver>,
    _callback: Closure<dyn FnMut()>,
}

impl Observer {
    fn new(screen: &HtmlElement, tx: UnboundedSender<Command>) -> Self {
        let callback = Closure::<dyn FnMut()>::new(move || {
            let _ = tx.unbounded_send(Command::Fit);
        });
        let observer = web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref()).ok();
        if let Some(observer) = &observer {
            observer.observe(screen);
        }
        Self {
            observer,
            _callback: callback,
        }
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        if let Some(observer) = &self.observer {
            observer.disconnect();
        }
    }
}
