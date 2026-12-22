//! Commenting on a passage of an assistant message: once a person selects text inside one
//! message, a Comment button floats under it; it opens the comment field, and Add comment puts
//! the quoted passage and the comment at the top of the composer ([`crate::passage`]).

use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::passage;
use crate::sheet::Sheet;

/// A selected passage: its text, whether it is code, and where the button goes.
#[derive(Clone, Debug, PartialEq)]
struct Selected {
    quote: String,
    code: bool,
    left: f64,
    top: f64,
}

/// The selection, when it lies inside one assistant message under `root`.
fn selected(root: &web_sys::Element) -> Option<Selected> {
    let selection = window().get_selection().ok()??;
    if selection.is_collapsed() || selection.range_count() == 0 {
        return None;
    }
    let entry = |node: Option<web_sys::Node>| -> Option<web_sys::Element> {
        let node = node?;
        let element = match node.dyn_ref::<web_sys::Element>() {
            Some(element) => element.clone(),
            None => node.parent_element()?,
        };
        element.closest(".entry.assistant").ok()?
    };
    let start = entry(selection.anchor_node())?;
    let end = entry(selection.focus_node())?;
    if start != end || !root.contains(Some(&start)) {
        return None;
    }
    let quote: String = selection.to_string().into();
    if quote.trim().is_empty() {
        return None;
    }
    let range = selection.get_range_at(0).ok()?;
    let in_code = |node: Option<web_sys::Node>| {
        node.and_then(|n| match n.dyn_ref::<web_sys::Element>() {
            Some(e) => Some(e.clone()),
            None => n.parent_element(),
        })
        .and_then(|e| e.closest("pre").ok().flatten())
        .is_some()
    };
    let code = in_code(selection.anchor_node()) && in_code(selection.focus_node());
    let rect = range.get_bounding_client_rect();
    Some(Selected {
        quote,
        code,
        left: rect.left() + rect.width() / 2.0,
        top: rect.bottom() + 6.0,
    })
}

/// The Comment button over a selected passage of an assistant message under `root`, and the
/// field it opens; Add comment hands the prompt text to `comment`.
// screen: passage-comment
#[component]
pub fn PassageComment(
    root: NodeRef<leptos::html::Div>,
    comment: Callback<String>,
) -> impl IntoView {
    let picked = RwSignal::new(None::<Selected>);
    let editing = RwSignal::new(None::<Selected>);
    let look = move || {
        // After the browser settles the selection.
        set_timeout(
            move || {
                let found = root
                    .get_untracked()
                    .and_then(|root| selected(root.unchecked_ref()));
                if picked.get_untracked() != found {
                    picked.set(found);
                }
            },
            std::time::Duration::ZERO,
        );
    };
    let up = window_event_listener(leptos::ev::mouseup, move |_| look());
    let keys = window_event_listener(leptos::ev::keyup, move |_| look());
    let touch = window_event_listener(leptos::ev::touchend, move |_| look());
    on_cleanup(move || {
        up.remove();
        keys.remove();
        touch.remove();
    });
    let button = move || {
        picked.get().map(|at| {
            let style = format!("left: {}px; top: {}px", at.left, at.top);
            let open = at.clone();
            view! {
                <button
                    class="passage-comment-button"
                    data-action="comment-passage"
                    style=style
                    // Keeps the selection while the button is pressed.
                    on:mousedown=|ev| ev.prevent_default()
                    on:click=move |_| {
                        picked.set(None);
                        editing.set(Some(open.clone()));
                    }
                >
                    "Comment"
                </button>
            }
        })
    };
    let field = move || {
        editing.get().map(|at| {
            let text = RwSignal::new(String::new());
            let close = Callback::new(move |()| editing.set(None));
            let add = {
                let at = at.clone();
                move |ev: leptos::ev::SubmitEvent| {
                    ev.prevent_default();
                    if let Some(prompt) = passage::prompt(&at.quote, &text.get_untracked(), at.code) {
                        comment.run(prompt);
                    }
                    editing.set(None);
                }
            };
            view! {
                <Sheet title=Signal::stored("Comment on selection".to_owned()) close=close kind="passage-comment">
                    <blockquote class="passage-quote" class:code=at.code>{at.quote.clone()}</blockquote>
                    <form class="form-fields" on:submit=add>
                        <input
                            name="passage-comment"
                            placeholder="Add a comment…"
                            aria-label="Comment"
                            autocomplete="off"
                            autofocus=true
                            prop:value=move || text.get()
                            on:input=move |ev| text.set(event_target_value(&ev))
                        />
                        <div class="actions">
                            <button class="secondary" type="button" on:click=move |_| close.run(())>"Cancel"</button>
                            <button class="primary" type="submit" data-action="add-comment">"Add comment"</button>
                        </div>
                    </form>
                </Sheet>
            }
        })
    };
    view! {
        {button}
        {field}
    }
}
