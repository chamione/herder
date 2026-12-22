//! Starting a session: New session lists where it can run (`ProjectPicker`), and the pick
//! opens the draft (`DraftSessionView`), an empty chat whose first message creates the session
//! on that machine and sends it there.

use herder_protocol::{Account, AccountId, CommandBody, CommandResult, PermissionMode};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::composer::{Attached, Composer, ModelPicker};
use crate::fleet::{self, Target};
use crate::session_view::Opened;
use crate::starting;

/// New session: one row per project of each connected machine, then a chat on each, with a
/// search once there are many, and Add project for a folder that is none yet. A row opens its
/// draft.
// screen: new-session
#[component]
pub fn NewSession(ctx: Ctx, pick: Callback<Target>, add_project: Callback<()>) -> impl IntoView {
    let search = RwSignal::new(String::new());
    let machines = ctx.machines;
    let targets = Memo::new(move |_| machines.with(|machines| fleet::targets(machines)));
    let rows = move || {
        let needle = search.get().trim().to_lowercase();
        let shown: Vec<Target> = targets
            .get()
            .into_iter()
            .filter(|t| {
                needle.is_empty()
                    || t.title.to_lowercase().contains(&needle)
                    || t.machine.to_lowercase().contains(&needle)
            })
            .collect();
        if shown.is_empty() {
            return view! {
                <p class="empty">"No connected machine runs sessions. Add one, or wait until it is online."</p>
            }
            .into_any();
        }
        let rows = shown
            .into_iter()
            .map(|target| {
                let chat = target.project_id.is_none();
                let (title, machine) = (target.title.clone(), target.machine.clone());
                let id = target
                    .project_id
                    .as_ref()
                    .map_or_else(|| format!("chat:{}", target.host_id), ToString::to_string);
                view! {
                    <li class="session">
                        <button class="task-row" data-target=id on:click=move |_| pick.run(target.clone())>
                            <span class="row-icon" aria-hidden="true">{if chat { "◌" } else { "▤" }}</span>
                            <span class="task-text">
                                <span class="session-title">{title}</span>
                                <span class="task-line secondary-text">{machine}</span>
                            </span>
                        </button>
                    </li>
                }
            })
            .collect_view();
        view! { <ul class="sessions card">{rows}</ul> }.into_any()
    };
    view! {
        <div class="new-session">
            <Show when=move || targets.with(|t| t.len() > 8)>
                <input
                    class="search"
                    type="search"
                    placeholder="Search projects"
                    aria-label="Search projects"
                    on:input=move |ev| search.set(event_target_value(&ev))
                />
            </Show>
            {rows}
            <ul class="sessions card">
                <li class="session">
                    <button class="task-row" data-action="new-project" on:click=move |_| add_project.run(())>
                        <span class="row-icon" aria-hidden="true">"+"</span>
                        <span class="task-text">
                            <span class="session-title">"Add project…"</span>
                            <span class="task-line secondary-text">"A repository or folder on a machine"</span>
                        </span>
                    </button>
                </li>
            </ul>
        </div>
    }
}

/// The draft: what the new session will run on, and the composer, whose first message creates
/// it. `opened` runs with the session once it is created and the message sent.
// screen: draft-session
#[component]
pub fn DraftSession(ctx: Ctx, target: Target, opened: Callback<Opened>) -> impl IntoView {
    let host_id = target.host_id.clone();
    let machine = {
        let host_id = host_id.clone();
        Memo::new(move |_| {
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .find(|m| m.host_id == host_id)
                    .map(|m| m.accounts.clone())
                    .unwrap_or_default()
            })
        })
    };
    let project = target.project_id.as_ref().and_then(|id| {
        ctx.machines.with_untracked(|machines| {
            machines
                .iter()
                .find(|m| m.host_id == host_id)
                .and_then(|m| m.projects.iter().find(|p| &p.project_id == id).cloned())
        })
    });
    let account = RwSignal::new(
        project
            .as_ref()
            .and_then(|p| p.default_account.clone())
            .or_else(|| machine.with_untracked(|accounts| first_account(accounts))),
    );
    let mode = RwSignal::new(
        project
            .as_ref()
            .and_then(|p| p.default_permission_mode)
            .unwrap_or(PermissionMode::Ask),
    );
    let model = RwSignal::new(String::new());
    let skills = {
        let host_id = host_id.clone();
        Signal::derive(move || {
            let account = account.get();
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .find(|m| m.host_id == host_id)
                    .map(|m| starting::for_draft(m, account.as_ref()))
                    .unwrap_or_default()
            })
        })
    };
    let text = RwSignal::new(String::new());
    let images = RwSignal::new(Vec::<Attached>::new());
    let error = RwSignal::new(None::<String>);
    let starting = RwSignal::new(None::<String>);

    let client = ctx.client.clone();
    let send = {
        let target = target.clone();
        Callback::new(move |()| {
            let Some(account_id) = account.get_untracked() else {
                error.set(Some(format!("{} has no accounts yet.", target.machine)));
                return;
            };
            let provider = machine.with_untracked(|accounts| {
                accounts
                    .iter()
                    .find(|a| a.account_id == account_id)
                    .map(|a| a.provider.clone())
            });
            let prompt = text.get_untracked();
            let attached = images.get_untracked();
            let model = model.get_untracked();
            let create = CommandBody::CreateSession {
                repo: None,
                project_id: target.project_id.clone(),
                chat: target.project_id.is_none(),
                branch: None,
                account_id: Some(account_id),
                provider,
                model: (!model.is_empty()).then_some(model),
                permission_mode: Some(mode.get_untracked()),
                failover_pin: None,
            };
            starting.set(Some(prompt.clone()));
            error.set(None);
            let (client, host) = (client.clone(), target.host_id.clone());
            spawn_local(async move {
                let started = async {
                    let session_id = match client.send(host.clone(), create).await {
                        Ok(CommandResult::SessionCreated { session_id }) => session_id,
                        Ok(_) => return Err("The machine did not create a session.".to_owned()),
                        Err(err) => return Err(err.to_string()),
                    };
                    let prompt = CommandBody::SendPrompt {
                        session_id: session_id.clone(),
                        text: prompt,
                        images: attached.iter().map(|a| a.image.clone()).collect(),
                        files: Vec::new(),
                    };
                    client
                        .send(host.clone(), prompt)
                        .await
                        .map_err(|err| err.to_string())?;
                    Ok(session_id)
                };
                match started.await {
                    Ok(session_id) => opened.run(Opened {
                        via: host,
                        session_id,
                    }),
                    Err(why) => {
                        starting.set(None);
                        error.set(Some(why));
                    }
                }
            });
        })
    };
    let heading = match &target.project_id {
        Some(_) => format!("{} on {}", target.title, target.machine),
        None => format!("A chat on {}", target.machine),
    };
    view! {
        <div class="session-view draft">
            <div class="transcript">
                <div class="transcript-column draft-column">
                    {move || match starting.get() {
                        Some(prompt) => view! {
                            <div class="entry user"><div class="bubble"><span class="bubble-text">{prompt}</span></div></div>
                            <p class="status"><span class="spinner" aria-hidden="true"></span>
                                {format!("Starting a session on {}…", target.machine)}
                            </p>
                        }
                        .into_any(),
                        None => view! {
                            <div class="draft-heading">
                                <h2>"What should herder do?"</h2>
                                <p class="secondary-text">{heading.clone()}</p>
                            </div>
                        }
                        .into_any(),
                    }}
                </div>
            </div>
            <div class="session-foot">
                <Composer
                    text=text
                    images=images
                    error=error
                    running=Signal::stored(false)
                    disabled=Signal::derive(move || starting.with(Option::is_some))
                    placeholder=Signal::stored("Message".to_owned())
                    send=send
                    stop=Callback::new(|()| ())
                    skills=skills
                >
                    <ModelPicker
                        accounts=Signal::derive(move || machine.get())
                        account=account
                        model=model
                        mode=mode
                        pick_account=Callback::new(move |picked: Account| account.set(Some(picked.account_id)))
                        pick_model=Callback::new(move |picked: String| model.set(picked))
                        pick_mode=Callback::new(move |picked| mode.set(picked))
                    />
                </Composer>
            </div>
        </div>
    }
}

/// The account a draft starts on: the first that is not fallback-only, else the first.
fn first_account(accounts: &[Account]) -> Option<AccountId> {
    accounts
        .iter()
        .find(|a| !a.fallback)
        .or(accounts.first())
        .map(|a| a.account_id.clone())
}
