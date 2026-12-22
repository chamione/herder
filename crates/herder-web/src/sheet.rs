//! A sheet over the window, as the Mac's: a title, Cancel, what it asks, and its action. A
//! narrow window shows it full width, from the bottom. Escape cancels it.

use leptos::prelude::*;

/// A sheet titled `title`, closed by `close`, holding `children`.
#[component]
pub fn Sheet(
    title: Signal<String>,
    close: Callback<()>,
    /// Marks the sheet for tests and the stylesheet.
    #[prop(into)]
    kind: String,
    children: Children,
) -> impl IntoView {
    view! {
        <div class="sheet-backdrop" on:click=move |_| close.run(())>
            <div
                class="sheet"
                data-sheet=kind
                role="dialog"
                aria-modal="true"
                aria-label=move || title.get()
                on:click=|ev| ev.stop_propagation()
                on:keydown=move |ev| {
                    if ev.key() == "Escape" {
                        close.run(());
                    }
                }
            >
                <header class="sheet-header">
                    <button class="link cancel" data-action="cancel" on:click=move |_| close.run(())>
                        "Cancel"
                    </button>
                    <h2>{move || title.get()}</h2>
                </header>
                <div class="sheet-body">{children()}</div>
            </div>
        </div>
    }
}

/// A change that loses something for good, stated in full before it is made: what it does,
/// where, what goes with it and what can't be undone; `confirm` makes it.
#[component]
pub fn Confirm(
    #[prop(into)] title: String,
    #[prop(into)] verb: String,
    #[prop(into)] scope: String,
    consequences: Vec<String>,
    #[prop(into)] irreversible: String,
    confirm: Callback<()>,
    close: Callback<()>,
) -> impl IntoView {
    let consequences = consequences
        .into_iter()
        .map(|line| view! { <li>{line}</li> })
        .collect_view();
    view! {
        <Sheet title=Signal::stored(title) close=close kind="confirm">
            <p class="confirm-scope">{scope}</p>
            <ul class="consequences">{consequences}</ul>
            <p class="irreversible">
                <span class="glyph warning" aria-hidden="true"></span>
                {irreversible}
            </p>
            <div class="actions">
                <button class="secondary" on:click=move |_| close.run(())>"Cancel"</button>
                <button class="destructive" data-action="confirm" on:click=move |_| confirm.run(())>
                    {verb}
                </button>
            </div>
        </Sheet>
    }
}
