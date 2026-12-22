//! The composer (`ComposerBox`): the prompt, the images attached to it, the model menu and
//! send, which turns into stop while a turn runs with an empty prompt. A session and a draft
//! use it alike; what sending does is theirs.

use herder_client_core::catalog_entry;
use herder_protocol::{
    Account, AccountId, IMAGE_MEDIA_TYPES, Image, MAX_IMAGE_BYTES, PermissionMode, Provider,
    SessionSkill,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

use crate::session::{MODES, mode_description, mode_label};
use crate::skill_picker::{self, SkillPicker};
use crate::starting;

/// An image attached to the prompt, with its file's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    pub name: String,
    pub image: Image,
}

/// The composer: `text` and `images` are the prompt, which `send` takes; `error` shows above
/// it. While `running`, an empty prompt's button is stop, which runs `stop`. Typing `$` offers
/// `skills`. The model menu goes in as its children.
// screen: composer
#[component]
pub fn Composer(
    text: RwSignal<String>,
    images: RwSignal<Vec<Attached>>,
    error: RwSignal<Option<String>>,
    #[prop(into)] running: Signal<bool>,
    #[prop(into)] disabled: Signal<bool>,
    #[prop(into)] placeholder: Signal<String>,
    send: Callback<()>,
    stop: Callback<()>,
    #[prop(optional, into)] skills: Option<Signal<Vec<SessionSkill>>>,
    children: Children,
) -> impl IntoView {
    let closed = RwSignal::new(None::<String>);
    let offered = skill_picker::shown(text, skills.unwrap_or_default(), closed);
    let prompt = NodeRef::<leptos::html::Textarea>::new();
    let choose = Callback::new(move |name: String| {
        text.update(|text| *text = starting::complete(text, &name));
        if let Some(prompt) = prompt.get_untracked() {
            let _ = prompt.focus();
        }
    });
    let empty = move || text.with(|text| text.trim().is_empty()) && images.with(Vec::is_empty);
    let stops = move || running.get() && empty();
    let submit = move || {
        if disabled.get_untracked() {
            return;
        }
        if stops() {
            stop.run(());
        } else if !empty() {
            send.run(());
        }
    };
    let keydown = move |ev: web_sys::KeyboardEvent| {
        // While skills are offered, Return or Tab takes the first and Escape closes the list.
        let first = offered.with_untracked(|offered| offered.first().map(|s| s.name.clone()));
        if let Some(first) = first {
            match ev.key().as_str() {
                "Enter" | "Tab" if !ev.shift_key() && !ev.is_composing() => {
                    ev.prevent_default();
                    choose.run(first);
                    return;
                }
                "Escape" => {
                    ev.prevent_default();
                    closed.set(Some(text.get_untracked()));
                    return;
                }
                _ => {}
            }
        }
        // Return sends; Shift-Return, or Return while an input method composes, is a newline.
        if ev.key() == "Enter" && !ev.shift_key() && !ev.is_composing() {
            ev.prevent_default();
            if !empty() {
                submit();
            }
        }
    };
    let attach = move |ev: leptos::ev::Event| {
        let Some(input) = ev
            .target()
            .and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        let files: Vec<web_sys::File> = input
            .files()
            .map(|list| (0..list.length()).filter_map(|at| list.get(at)).collect())
            .unwrap_or_default();
        input.set_value("");
        spawn_local(async move {
            for file in files {
                match read_image(&file).await {
                    Ok(image) => images.update(|images| {
                        images.push(Attached {
                            name: file.name(),
                            image,
                        });
                    }),
                    Err(why) => error.set(Some(why)),
                }
            }
        });
    };
    let chips = move || {
        images
            .get()
            .into_iter()
            .enumerate()
            .map(|(at, attached)| {
                view! {
                    <span class="attachment-chip">
                        <span class="attachment-name">{attached.name}</span>
                        <button
                            class="chip-remove"
                            title="Remove"
                            aria-label="Remove image"
                            on:click=move |_| images.update(|images| {
                                if at < images.len() {
                                    images.remove(at);
                                }
                            })
                        >
                            "×"
                        </button>
                    </span>
                }
            })
            .collect_view()
    };
    view! {
        <div class="composer">
            {move || error.get().map(|error| view! { <p class="composer-error error">{error}</p> })}
            <Show when=move || images.with(|images| !images.is_empty())>
                <div class="attachments">{chips}</div>
            </Show>
            <SkillPicker shown=offered choose=choose />
            <textarea
                node_ref=prompt
                class="prompt"
                rows="1"
                placeholder=move || placeholder.get()
                aria-label="Message"
                prop:value=move || text.get()
                prop:disabled=move || disabled.get()
                on:input=move |ev| text.set(event_target_value(&ev))
                on:keydown=keydown
            ></textarea>
            <div class="composer-row">
                <label class="icon-button attach" title="Attach images">
                    <input
                        type="file"
                        accept=IMAGE_MEDIA_TYPES.join(",")
                        multiple
                        on:change=attach
                    />
                    <span aria-hidden="true">"+"</span>
                    <span class="visually-hidden">"Attach images"</span>
                </label>
                <div class="composer-menus">{children()}</div>
                <button
                    class="send"
                    class:stop=stops
                    data-action=move || if stops() { "stop" } else { "send" }
                    title=move || if stops() { "Stop" } else { "Send" }
                    aria-label=move || if stops() { "Stop" } else { "Send" }
                    prop:disabled=move || disabled.get() || (empty() && !running.get())
                    on:click=move |_| submit()
                >
                    <span aria-hidden="true">{move || if stops() { "■" } else { "↑" }}</span>
                </button>
            </div>
        </div>
    }
}

/// The image `file`, when it is one a prompt can carry.
async fn read_image(file: &web_sys::File) -> Result<Image, String> {
    let name = file.name();
    let media_type = file.type_();
    if !IMAGE_MEDIA_TYPES.contains(&media_type.as_str()) {
        return Err(format!("{name} is not a PNG, JPEG, GIF or WebP image."));
    }
    if file.size() > MAX_IMAGE_BYTES as f64 {
        return Err(format!(
            "{name} is over {} MB.",
            MAX_IMAGE_BYTES / 1024 / 1024
        ));
    }
    let buffer = wasm_bindgen_futures::JsFuture::from(file.array_buffer())
        .await
        .map_err(|_| format!("Cannot read {name}."))?;
    Ok(Image {
        media_type,
        data: herder_protocol::Bytes(js_sys::Uint8Array::new(&buffer).to_vec()),
    })
}

/// A provider's name, as the catalog gives it.
pub fn provider_name(provider: &Provider) -> String {
    catalog_entry(provider).map_or_else(
        || provider.as_str().to_owned(),
        |entry| entry.display_name.to_owned(),
    )
}

/// The account, model and permission mode menu (`ModelPicker`): a chip with the model's
/// name that opens the menu. `accounts` are the machine's; picking one, a model or a mode runs
/// `pick_account`, `pick_model` or `pick_mode`.
// screen: model-picker
#[component]
pub fn ModelPicker(
    #[prop(into)] accounts: Signal<Vec<Account>>,
    #[prop(into)] account: Signal<Option<AccountId>>,
    #[prop(into)] model: Signal<String>,
    #[prop(into)] mode: Signal<PermissionMode>,
    pick_account: Callback<Account>,
    pick_model: Callback<String>,
    pick_mode: Callback<PermissionMode>,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let current = move || {
        let account = account.get();
        accounts.with(|accounts| {
            accounts
                .iter()
                .find(|a| Some(&a.account_id) == account.as_ref())
                .cloned()
        })
    };
    let chip = move || {
        let model = model.get();
        let account = current().map(|a| a.label);
        match (model.is_empty(), account) {
            (false, _) => model,
            (true, Some(label)) => label,
            (true, None) => "Pick an account".to_owned(),
        }
    };
    let account_options = move || {
        let picked = account.get();
        accounts
            .get()
            .into_iter()
            .map(|a| {
                let id = a.account_id.to_string();
                let selected = Some(&a.account_id) == picked.as_ref();
                let label = format!("{} · {}", a.label, provider_name(&a.provider));
                view! { <option value=id selected=selected>{label}</option> }
            })
            .collect_view()
    };
    let on_account = move |ev: leptos::ev::Event| {
        let id = event_target_value(&ev);
        let picked = accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .find(|a| a.account_id.as_str() == id)
                .cloned()
        });
        if let Some(picked) = picked {
            pick_account.run(picked);
        }
    };
    let mode_options = move || {
        let picked = mode.get();
        MODES
            .iter()
            .map(|&m| {
                view! {
                    <label class="mode" title=mode_description(m)>
                        <input
                            type="radio"
                            name="permission-mode"
                            value=crate::session::mode_name(m)
                            prop:checked=m == picked
                            on:change=move |_| pick_mode.run(m)
                        />
                        <span class="mode-name">{mode_label(m)}</span>
                        <span class="mode-description secondary-text">{mode_description(m)}</span>
                    </label>
                }
            })
            .collect_view()
    };
    view! {
        <div class="model-picker">
            <button
                class="chip model-chip"
                data-action="model-menu"
                aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|open| *open = !*open)
            >
                <span class="chip-text">{chip}</span>
                <span aria-hidden="true">" ▾"</span>
            </button>
            <Show when=move || open.get()>
                <div class="picker-panel" role="dialog" aria-label="Account, model and permissions">
                    <label for="picker-account">"Account"</label>
                    <select id="picker-account" name="account" on:change=on_account>
                        {move || current().is_none().then(|| view! { <option value="" selected>"Pick an account"</option> })}
                        {account_options}
                    </select>
                    <label for="picker-model">"Model"</label>
                    <input
                        id="picker-model"
                        name="model"
                        placeholder="The account's default"
                        prop:value=move || model.get()
                        on:change=move |ev| pick_model.run(event_target_value(&ev).trim().to_owned())
                    />
                    <fieldset class="modes">
                        <legend>"Permissions"</legend>
                        {mode_options}
                    </fieldset>
                    <button class="secondary" on:click=move |_| open.set(false)>"Done"</button>
                </div>
            </Show>
        </div>
    }
}
