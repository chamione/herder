//! An agent asking for a secret: to be supplied one (`request_secret`), or to store one it
//! read (`store_secret`). The value goes from the browser straight to the machine's hub, as
//! its owner, with their passkey; the agent only learns that it was stored.

use herder_client_core::{Error, Machine};
use herder_protocol::{
    CommandBody, CommandResult, HostId, Role, SecretInfo, SecretValue, SessionId,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::fetch;
use crate::markdown;
use crate::session::{PendingApproval, duration};
use crate::session_parts::deny;
use crate::session_view::{Here, why};
use crate::transcript;

/// The hub a machine keeps its secrets on, as this browser reaches it.
#[derive(Clone, Debug, PartialEq)]
struct Hub {
    host_id: HostId,
    name: String,
    /// Its sets' names.
    sets: Vec<String>,
    secrets: Vec<SecretInfo>,
}

/// The hub the machine `via` keeps secrets on, which this browser is an owner of, with its
/// sets; or why it cannot store there.
async fn owned_hub(ctx: &Ctx, via: &HostId) -> Result<Hub, String> {
    let client = &ctx.client;
    let linked = match client.send(via.clone(), CommandBody::GetHubLink).await {
        Ok(CommandResult::HubLink {
            is_hub: false,
            hub: Some(hub),
            ..
        }) if hub.secrets => hub,
        // A machine that cannot link to a hub refuses the question.
        Ok(_) | Err(Error::Rejected { .. }) => {
            return Err("This machine is not linked to a hub with Secrets on. Link it to one on its page, under Secrets.".to_owned());
        }
        Err(err) => return Err(err.to_string()),
    };
    let hub: Option<Machine> = ctx.machines.with_untracked(|machines| {
        machines
            .iter()
            .find(|m| m.fingerprint.eq_ignore_ascii_case(&linked.fingerprint))
            .cloned()
    });
    let Some(hub) = hub else {
        return Err("This browser is not signed in to the machine's hub. Sign in to the hub as an owner to store secrets there.".to_owned());
    };
    if hub.role != Some(Role::Owner) {
        return Err(format!(
            "Only the owners of {} store secrets there. Ask one of them to allow this.",
            hub.name
        ));
    }
    match client
        .send(hub.host_id.clone(), CommandBody::ListSecrets)
        .await
    {
        Ok(CommandResult::Secrets { sets, secrets }) => Ok(Hub {
            host_id: hub.host_id,
            name: hub.name,
            sets: sets.into_iter().map(|set| set.name).collect(),
            secrets,
        }),
        Ok(_) => Err("The hub did not list its secrets.".to_owned()),
        Err(err) => Err(err.to_string()),
    }
}

/// The sets to store in: the hub's, with the one the agent asked for first when the hub lacks
/// it, since storing creates it.
fn choices(asked: &str, sets: &[String]) -> Vec<String> {
    if sets.iter().any(|set| set == asked) {
        sets.to_vec()
    } else {
        std::iter::once(asked.to_owned())
            .chain(sets.iter().cloned())
            .collect()
    }
}

/// What storing needs, besides the value.
struct Store {
    session_id: SessionId,
    approval_id: herder_protocol::ApprovalId,
    set: String,
    name: String,
    description: String,
}

/// Puts `value` in the hub's set, creating it first if need be, and tells the session's
/// machine it was stored; each signed with the person's passkey.
async fn store(
    ctx: &Ctx,
    via: HostId,
    hub: &Hub,
    value: SecretValue,
    what: Store,
) -> Result<(), String> {
    let (client, passkeys) = (&ctx.client, &ctx.passkeys);
    if !hub.sets.contains(&what.set) {
        let create = CommandBody::CreateSecretSet {
            set: what.set.clone(),
            assertion: None,
        };
        fetch::send_signed(client, passkeys, hub.host_id.clone(), create).await?;
    }
    let put = CommandBody::PutSecret {
        set: what.set.clone(),
        name: what.name,
        description: what.description,
        value,
        assertion: None,
    };
    fetch::send_signed(client, passkeys, hub.host_id.clone(), put).await?;
    let confirm = CommandBody::ConfirmSecretStored {
        session_id: what.session_id,
        approval_id: what.approval_id,
        set: what.set,
        assertion: None,
    };
    fetch::send_signed(client, passkeys, via, confirm).await?;
    Ok(())
}

/// The hub, once asked: loaded when the card shows.
fn load_hub(here: &Here) -> RwSignal<Option<Result<Hub, String>>> {
    let hub = RwSignal::new(None);
    let (ctx, via) = (here.ctx.get_value(), here.via.get_value());
    spawn_local(async move {
        hub.set(Some(owned_hub(&ctx, &via).await));
    });
    hub
}

/// The set picker: the hub's sets, the agent's first; it picks where the value goes.
#[component]
fn SetPicker(
    asked: String,
    hub: RwSignal<Option<Result<Hub, String>>>,
    set: RwSignal<String>,
) -> impl IntoView {
    let options = move || {
        let sets = hub.with(|hub| match hub {
            Some(Ok(hub)) => hub.sets.clone(),
            _ => Vec::new(),
        });
        choices(&asked, &sets)
            .into_iter()
            .map(|name| {
                let selected = set.get() == name;
                view! { <option value=name.clone() selected=selected>{name.clone()}</option> }
            })
            .collect_view()
    };
    view! {
        <select class="field set-picker" id="secret-set" aria-label="Set" on:change=move |ev| set.set(event_target_value(&ev))>
            {options}
        </select>
    }
}

/// An agent asks the owner for a secret it does not have: where it goes, why the agent needs
/// it, and the value, which goes straight to the hub.
// screen: secret-request
#[component]
pub fn SecretRequestCard(here: Here, approval: PendingApproval, more: usize) -> impl IntoView {
    let Some(request) = approval.secret_request.clone() else {
        return ().into_any();
    };
    let hub = load_hub(&here);
    let set = RwSignal::new(request.set.clone());
    let value = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let storing = RwSignal::new(false);
    let replaces = {
        let (name, asked_set, replaces) =
            (request.name.clone(), request.set.clone(), request.replaces);
        move || {
            let set = set.get();
            hub.with(|hub| match hub {
                Some(Ok(hub)) => hub.secrets.iter().any(|s| s.set == set && s.name == name),
                _ => set == asked_set && replaces,
            })
        }
    };
    let destination = move || {
        let to = set.get();
        hub.with(|hub| match hub {
            Some(Ok(hub)) => format!("→ {to} · {}", hub.name),
            _ => format!("→ {to}"),
        })
    };
    let since = herder_protocol::Timestamp::now().as_second() - approval.since.as_second();
    let submit = {
        let (request, approval_id) = (request.clone(), approval.id.clone());
        move || {
            let text = value.get_untracked();
            if text.is_empty() {
                return error.set(Some("Enter or paste the value.".to_owned()));
            }
            let Some(secret) = SecretValue::new(text) else {
                return error.set(Some(
                    "The value is longer than 64 KiB, or holds a NUL.".to_owned(),
                ));
            };
            let Some(Ok(known)) = hub.get_untracked() else {
                let why = hub
                    .get_untracked()
                    .and_then(Result::err)
                    .unwrap_or_else(|| "The hub has not answered yet.".to_owned());
                return error.set(Some(why));
            };
            let to = set.get_untracked();
            // The agent's description, else the one the hub keeps for the secret.
            let description = if request.description.trim().is_empty() {
                known
                    .secrets
                    .iter()
                    .find(|s| s.set == to && s.name == request.name)
                    .map(|s| s.description.clone())
                    .unwrap_or_default()
            } else {
                request.description.clone()
            };
            let what = Store {
                session_id: here.session_id.get_value(),
                approval_id: approval_id.clone(),
                set: to,
                name: request.name.clone(),
                description,
            };
            let (ctx, via) = (here.ctx.get_value(), here.via.get_value());
            storing.set(true);
            error.set(None);
            spawn_local(async move {
                match store(&ctx, via, &known, secret, what).await {
                    Ok(()) => value.set(String::new()),
                    Err(why) => error.set(Some(why)),
                }
                storing.set(false);
            });
        }
    };
    let submit_key = submit.clone();
    let approval_id = approval.id.clone();
    let why_lines = why(
        approval.routed_to,
        approval.reason,
        approval.note.as_deref(),
    )
    .into_iter()
    .map(|line| view! { <p class="request-why secondary-text">{line}</p> })
    .collect_view();
    let more = (more > 0).then(
        || view! { <span class="request-more secondary-text">{format!("+{more} more")}</span> },
    );
    let name = request.name.clone();
    view! {
        <section
            class="request-card secret-request"
            data-approval=approval.id.to_string()
            aria-label=format!("Secret requested: {name}")
        >
            <header class="request-head">
                <span class="request-kind"><span aria-hidden="true">"⚿ "</span>"Secret"</span>
                <span class="mono secret-name">{name.clone()}</span>
                <span class="secondary-text">{format!("{} ago", duration(since))}</span>
                {more}
                <span class="spacer"></span>
                <button class="secondary" data-action="decline" on:click=move |_| deny(&here, approval_id.clone())>"Decline"</button>
            </header>
            <div class="secret-destination">
                <span class="chip" title=move || format!("Stores in {}; pick another set below", destination())>{destination}</span>
                {move || replaces().then(|| view! {
                    <span class="chip warning" title="That set already holds it: storing replaces its value.">"Replaces its value"</span>
                })}
            </div>
            {why_lines}
            <div class="secret-hint markdown" inner_html=markdown::html(&request.description)></div>
            <label class="secret-row">
                <span class="secondary-text">"Set"</span>
                <SetPicker asked=request.set.clone() hub=hub set=set />
            </label>
            <div class="secret-value">
                <input
                    class="field"
                    id="secret-value"
                    type="password"
                    autocomplete="off"
                    placeholder="Value"
                    aria-label="Value"
                    title="Goes straight to the hub. The agent only learns that it was stored."
                    prop:value=move || value.get()
                    on:input=move |ev| value.set(event_target_value(&ev))
                    on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Enter" { submit_key() }
                />
                <button
                    class="primary"
                    data-action="store"
                    prop:disabled=move || storing.get() || value.with(String::is_empty)
                    on:click=move |_| submit()
                >
                    {move || if storing.get() { "Storing…" } else { "Store" }}
                </button>
            </div>
            <p class="secondary-text footnote">"Goes straight to the hub. The agent only learns that it was stored."</p>
            {move || error.get().map(|e| view! { <p class="error secret-error">{e}</p> })}
            {move || hub.with(|hub| match hub {
                Some(Err(why)) => Some(view! { <p class="secondary-text secret-hub">{why.clone()}</p> }),
                _ => None,
            })}
        </section>
    }
    .into_any()
}

/// An agent asks to store a secret it read from a file on the hub: from where, in which set,
/// what happens to the file. Allow stores it; the person picks only the set.
// screen: secret-store
#[component]
pub fn SecretStoreAsk(here: Here, approval: PendingApproval, more: usize) -> impl IntoView {
    let Some(secret) = approval.secret.clone() else {
        return ().into_any();
    };
    let hub = load_hub(&here);
    let set = RwSignal::new(secret.set.clone());
    let error = RwSignal::new(None::<String>);
    let storing = RwSignal::new(false);
    let question = {
        let name = secret.name.clone();
        move || {
            let on = hub.with(|hub| match hub {
                Some(Ok(hub)) => hub.name.clone(),
                _ => "its hub".to_owned(),
            });
            format!("Store {name} on {on}?")
        }
    };
    let allow = {
        let (secret, approval_id) = (secret.clone(), approval.id.clone());
        move |_| {
            let Some(Ok(known)) = hub.get_untracked() else {
                let why = hub
                    .get_untracked()
                    .and_then(Result::err)
                    .unwrap_or_else(|| "The hub has not answered yet.".to_owned());
                return error.set(Some(why));
            };
            let (ctx, via) = (here.ctx.get_value(), here.via.get_value());
            let what = Store {
                session_id: here.session_id.get_value(),
                approval_id: approval_id.clone(),
                set: set.get_untracked(),
                name: secret.name.clone(),
                description: secret.description.clone(),
            };
            storing.set(true);
            error.set(None);
            spawn_local(async move {
                let take = CommandBody::GetSecretToStore {
                    session_id: what.session_id.clone(),
                    approval_id: what.approval_id.clone(),
                };
                let stored = match ctx.client.send(via.clone(), take).await {
                    Ok(CommandResult::SecretToStore { value }) => {
                        store(&ctx, via, &known, value, what).await
                    }
                    Ok(_) => Err("The machine sent no secret to store.".to_owned()),
                    Err(err) => Err(err.to_string()),
                };
                if let Err(why) = stored {
                    error.set(Some(why));
                }
                storing.set(false);
            });
        }
    };
    let approval_id = approval.id.clone();
    let more = (more > 0).then(
        || view! { <span class="request-more secondary-text">{format!("+{more} more")}</span> },
    );
    let description = (!secret.description.trim().is_empty())
        .then(|| view! { <p class="secondary-text">{secret.description.clone()}</p> });
    let file_after = if secret.delete_file_after {
        "Deleted once stored"
    } else {
        "Stays where it is"
    };
    view! {
        <section class="request-card approval secret-store" data-approval=approval.id.to_string() aria-label="Approval">
            <header class="request-head">
                <span class="request-kind">"Approval"</span>
                {more}
            </header>
            <p class="request-text">{question}</p>
            {description}
            <dl class="facts">
                <div class="fact">
                    <dt class="secondary-text">"From"</dt>
                    <dd class="mono">{format!("{} · {}", secret.path, transcript::size(secret.bytes))}</dd>
                </div>
                <div class="fact">
                    <dt class="secondary-text">"Set"</dt>
                    <dd><SetPicker asked=secret.set.clone() hub=hub set=set /></dd>
                </div>
                <div class="fact">
                    <dt class="secondary-text">"The file"</dt>
                    <dd>{file_after}</dd>
                </div>
                <div class="fact">
                    <dt class="secondary-text">"Fingerprint"</dt>
                    <dd class="mono">{secret.fingerprint.clone()}</dd>
                </div>
            </dl>
            {move || error.get().map(|e| view! { <p class="error secret-error">{e}</p> })}
            <div class="request-actions">
                <button class="secondary big" data-action="deny" on:click=move |_| deny(&here, approval_id.clone())>"Deny"</button>
                <button class="primary big" data-action="allow" prop:disabled=move || storing.get() on:click=allow>
                    {move || if storing.get() { "Storing…" } else { "Allow" }}
                </button>
            </div>
        </section>
    }
    .into_any()
}
