//! A hub's page (`HubPage`): its overview, with the hosts it backs up and your personal agent;
//! and for its owners its Secrets and its provider Logins. Values of secrets are typed here
//! and never shown again; a provider login runs in the hub's CLIProxyAPI, which keeps its
//! tokens: the browser sees only the sign-in URL and the address the provider sent it to.

use herder_client_core::Client;
use herder_protocol::{
    CommandBody, CommandResult, HostId, PersonalAgent, Provider, ProviderLogin, Role, SecretAccess,
    SecretInfo, SecretSet, SecretValue, Timestamp,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::hub::{self, HubStats, provider_name};
use crate::machine_view::watch;

/// What a hub said when asked, or why it did not.
#[derive(Clone, Debug, PartialEq)]
pub enum Load<T> {
    Asking,
    Loaded(T),
    Failed(String),
}

/// Sends `command` to `host_id`, saying a failure in words.
pub async fn ask(
    client: &Client,
    host_id: HostId,
    command: CommandBody,
) -> Result<CommandResult, String> {
    client
        .send(host_id, command)
        .await
        .map_err(|err| err.to_string())
}

/// A hub's page's tabs; Secrets and Logins are its owners'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Overview,
    Secrets,
    Logins,
}

/// A hub's page: its name and status, then its tabs.
// screen: hub-page
#[component]
pub fn HubPage(ctx: Ctx, host_id: HostId, open_jobs: Callback<HostId>) -> impl IntoView {
    let machine = watch(&ctx, host_id.clone());
    let tab = RwSignal::new(Tab::Overview);
    let owner =
        Memo::new(move |_| machine.with(|m| m.as_ref().and_then(|m| m.role)) == Some(Role::Owner));
    let person =
        Memo::new(move |_| machine.with(|m| m.as_ref().is_some_and(|m| m.person_id.is_some())));
    let stats = Memo::new(move |_| {
        machine.with(|m| m.as_ref().and_then(|m| HubStats::new(m, Timestamp::now())))
    });
    let tabs = move || {
        owner.get().then(|| {
            let button = move |which: Tab, label: &'static str| {
                view! {
                    <button
                        role="tab"
                        class="tab"
                        aria-selected=move || (tab.get() == which).to_string()
                        data-tab=label.to_lowercase()
                        on:click=move |_| tab.set(which)
                    >
                        {label}
                    </button>
                }
            };
            view! {
                <div class="tabs" role="tablist">
                    {button(Tab::Overview, "Overview")}
                    {button(Tab::Secrets, "Secrets")}
                    {button(Tab::Logins, "Logins")}
                </div>
            }
        })
    };
    let body = {
        let host_id = host_id.clone();
        move || {
            let (ctx, host_id) = (ctx.clone(), host_id.clone());
            match tab.get() {
                Tab::Secrets if owner.get() => {
                    view! { <HubSecrets ctx=ctx host_id=host_id /> }.into_any()
                }
                Tab::Logins if owner.get() => {
                    view! { <HubLogins ctx=ctx host_id=host_id /> }.into_any()
                }
                _ => {
                    let agent = person.get().then(|| {
                        view! { <PersonalAgentSettings ctx=ctx.clone() host_id=host_id.clone() owner=owner.get() /> }
                    });
                    let jobs = host_id.clone();
                    view! {
                        <Overview stats=stats />
                        <section class="page-section">
                            <h2 class="section-heading">"Scheduled jobs"</h2>
                            <ul class="sessions card">
                                <li class="session">
                                    <button class="task-row" data-action="open-jobs" on:click=move |_| open_jobs.run(jobs.clone())>
                                        <span class="task-text">
                                            <span class="session-title">"Scheduled jobs"</span>
                                            <span class="task-line secondary-text">"Prompts this hub runs on your machines on a schedule"</span>
                                        </span>
                                        <span class="chevron" aria-hidden="true">"›"</span>
                                    </button>
                                </li>
                            </ul>
                        </section>
                        {agent}
                    }
                    .into_any()
                }
            }
        }
    };
    view! {
        <div class="hub-page" data-host=host_id.to_string()>
            <p class="secondary-text">{move || stats.with(|s| s.as_ref().map(|s| s.status.clone()))}</p>
            {tabs}
            {body}
        </div>
    }
}

/// The hub's counts as chips, then a row per host it backs up with how current its copy is.
#[component]
fn Overview(stats: Memo<Option<HubStats>>) -> impl IntoView {
    move || {
        stats.get().map(|stats| {
            let chips = stats
                .chips
                .iter()
                .map(|chip| view! { <span class="tag">{chip.clone()}</span> })
                .collect_view();
            let hosts = if stats.hosts.is_empty() {
                view! {
                    <p class="secondary-text card padded">
                        "No machine backs up here yet. Turn on Backup on a machine’s page to keep its sessions on this hub."
                    </p>
                }
                .into_any()
            } else {
                let rows = stats
                    .hosts
                    .into_iter()
                    .map(|host| {
                        let mut line = vec![
                            if host.online { "Online" } else { "Offline" }.to_owned(),
                            match host.sessions {
                                1 => "1 session".to_owned(),
                                n => format!("{n} sessions"),
                            },
                        ];
                        if !host.top_projects.is_empty() {
                            line.push(host.top_projects.clone());
                        }
                        view! {
                            <li class="session" data-host=host.host_id.to_string()>
                                <span class=if host.online { "reach online" } else { "reach offline" } aria-hidden="true"></span>
                                <span class="task-text">
                                    <span class="session-title">{host.name.clone()}</span>
                                    <span class="task-line secondary-text">{line.join(" · ")}</span>
                                </span>
                                <span class="tag">{host.freshness.clone()}</span>
                            </li>
                        }
                    })
                    .collect_view();
                view! { <ul class="sessions card">{rows}</ul> }.into_any()
            };
            view! {
                <div class="chips">{chips}</div>
                <section class="page-section hub-hosts">
                    <h2 class="section-heading">"Machines it backs up"</h2>
                    {hosts}
                </section>
            }
        })
    }
}

/// Your personal agent on the hub: its name, which you set or leave to the hub's default;
/// and for owners the default name and the agent prompt every personal agent gets.
// screen: personal-agent-settings
#[component]
fn PersonalAgentSettings(ctx: Ctx, host_id: HostId, owner: bool) -> impl IntoView {
    let agent = RwSignal::new(Load::<PersonalAgent>::Asking);
    let error = RwSignal::new(None::<String>);
    let name = RwSignal::new(String::new());
    let default_name = RwSignal::new(String::new());
    let prompt = RwSignal::new(String::new());
    let client = ctx.client.clone();
    let send = Callback::new(move |command: CommandBody| {
        let (client, host_id) = (client.clone(), host_id.clone());
        spawn_local(async move {
            match ask(&client, host_id, command).await {
                Ok(CommandResult::PersonalAgent { agent: got }) => {
                    name.set(if got.named {
                        got.name.clone()
                    } else {
                        String::new()
                    });
                    default_name.set(got.default_name.clone());
                    prompt.set(got.prompt.clone());
                    agent.set(Load::Loaded(got));
                    error.set(None);
                }
                Ok(_) => error.set(Some("the hub did not say its personal agent".to_owned())),
                Err(err) if matches!(agent.get_untracked(), Load::Loaded(_)) => {
                    error.set(Some(err))
                }
                Err(err) => agent.set(Load::Failed(err)),
            }
        });
    });
    send.run(CommandBody::GetPersonalAgent);
    let body = move || match agent.get() {
        Load::Asking => view! { <p class="secondary-text">"Reading your agent…"</p> }.into_any(),
        Load::Failed(why) => {
            view! { <p class="error" role="alert">{format!("Couldn’t read your agent: {why}")}</p> }
                .into_any()
        }
        Load::Loaded(got) => {
            let defaults = owner.then(|| {
                view! {
                    <h3 class="sub-heading">"For everyone on this hub"</h3>
                    <label for="agent-default-name">"Default name"</label>
                    <input
                        id="agent-default-name"
                        autocomplete="off"
                        prop:value=move || default_name.get()
                        on:input=move |ev| default_name.set(event_target_value(&ev))
                    />
                    <label for="agent-prompt">"Agent prompt"</label>
                    <textarea
                        id="agent-prompt"
                        rows="4"
                        placeholder="What every personal agent is told, on top of herder’s own"
                        prop:value=move || prompt.get()
                        on:input=move |ev| prompt.set(event_target_value(&ev))
                    ></textarea>
                    <div class="actions">
                        <button
                            class="secondary"
                            data-action="save-agent-defaults"
                            disabled=move || default_name.with(|n| n.trim().is_empty())
                            on:click=move |_| send.run(CommandBody::SetPersonalAgentDefaults {
                                default_name: default_name.get_untracked().trim().to_owned(),
                                prompt: prompt.get_untracked(),
                            })
                        >
                            "Save for everyone"
                        </button>
                    </div>
                }
            });
            let state = if got.enabled {
                "On: it runs on one of the hub’s owners’ machines marked 24/7."
            } else {
                "Off on this hub: its owners turn it on under Integrations."
            };
            view! {
                <p class="caption secondary-text">{state}</p>
                <label for="agent-name">"Your agent’s name"</label>
                <form class="inline-add" on:submit=move |ev| {
                    ev.prevent_default();
                    let typed = name.get_untracked().trim().to_owned();
                    send.run(CommandBody::SetPersonalAgentName { name: (!typed.is_empty()).then_some(typed) });
                }>
                    <input
                        id="agent-name"
                        autocomplete="off"
                        placeholder=got.default_name.clone()
                        prop:value=move || name.get()
                        on:input=move |ev| name.set(event_target_value(&ev))
                    />
                    <button class="secondary" type="submit" data-action="save-agent-name">"Save"</button>
                </form>
                <p class="caption secondary-text">"Leave it empty to go by the hub’s default."</p>
                {defaults}
            }
            .into_any()
        }
    };
    view! {
        <section class="page-section personal-agent">
            <h2 class="section-heading">"Personal agent"</h2>
            <div class="card padded sheet">
                {body}
                {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
            </div>
        </section>
    }
}

/// The hub's sets, secrets and latest fetches.
type Secrets = (Vec<SecretSet>, Vec<SecretInfo>, Vec<SecretAccess>);

/// What the Secrets tab is editing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Editing {
    None,
    NewSet,
    /// Adding a secret to the set, or replacing one's value.
    Secret {
        set: String,
        name: Option<String>,
    },
}

/// A hub's Secrets tab, for its owners: each set with its secrets and the machines that get
/// it, then the latest fetches. Every change asks for your passkey.
// screen: hub-secrets
#[component]
fn HubSecrets(ctx: Ctx, host_id: HostId) -> impl IntoView {
    let machine = watch(&ctx, host_id.clone());
    let list = RwSignal::new(Load::<Secrets>::Asking);
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(Editing::None);
    let busy = RwSignal::new(false);
    let client = ctx.client.clone();
    let reload = {
        let (client, host_id) = (client.clone(), host_id.clone());
        Callback::new(move |()| {
            let (client, host_id) = (client.clone(), host_id.clone());
            spawn_local(async move {
                let listed = match ask(&client, host_id.clone(), CommandBody::ListSecrets).await {
                    Ok(CommandResult::Secrets { sets, secrets }) => Ok((sets, secrets)),
                    Ok(_) => Err("the hub did not list its secrets".to_owned()),
                    Err(err) => Err(err),
                };
                let audit = match ask(
                    &client,
                    host_id,
                    CommandBody::ListSecretAudit { before: None },
                )
                .await
                {
                    Ok(CommandResult::SecretAudit { entries }) => entries,
                    _ => Vec::new(),
                };
                list.set(match listed {
                    Ok((sets, secrets)) => Load::Loaded((sets, secrets, audit)),
                    Err(why) => Load::Failed(why),
                });
            });
        })
    };
    reload.run(());
    let change = {
        let (client, host_id) = (client.clone(), host_id.clone());
        Callback::new(move |command: CommandBody| {
            let (client, host_id) = (client.clone(), host_id.clone());
            busy.set(true);
            error.set(None);
            spawn_local(async move {
                let result = ask(&client, host_id, command).await;
                busy.set(false);
                match result {
                    Ok(_) => editing.set(Editing::None),
                    Err(err) => error.set(Some(err)),
                }
                reload.run(());
            });
        })
    };
    let host_name = move |id: &HostId| {
        machine.with_untracked(|m| {
            m.as_ref()
                .and_then(|m| m.hosts.iter().find(|h| &h.host_id == id))
                .map_or_else(|| id.to_string(), |h| h.host_name.clone())
        })
    };
    let sets = move || match list.get() {
        Load::Asking => view! { <p class="secondary-text">"Reading the secrets…"</p> }.into_any(),
        Load::Failed(why) => view! {
            <p class="error" role="alert">{format!("Couldn’t list the secrets: {why}")}</p>
            <button class="secondary" on:click=move |_| reload.run(())>"Try again"</button>
        }
        .into_any(),
        Load::Loaded((sets, secrets, audit)) => {
            let hosts: Vec<(HostId, String)> = machine.with_untracked(|m| {
                m.as_ref()
                    .map(|m| {
                        m.hosts
                            .iter()
                            .map(|h| (h.host_id.clone(), h.host_name.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            let empty = sets.is_empty().then(|| {
                view! {
                    <div class="empty-state">
                        <p class="empty">"No secrets yet"</p>
                        <p class="secondary-text">"Secrets live in sets. Create a set, add secrets to it, then choose which machines get it."</p>
                    </div>
                }
            });
            let cards = sets
                .into_iter()
                .map(|set| {
                    let inside: Vec<SecretInfo> =
                        secrets.iter().filter(|s| s.set == set.name).cloned().collect();
                    view! { <SetCard set=set secrets=inside hosts=hosts.clone() editing=editing busy=busy change=change /> }
                })
                .collect_view();
            let now = Timestamp::now();
            let fetches = if audit.is_empty() {
                view! { <li class="session secondary-text">"No session has fetched a secret yet"</li> }.into_any()
            } else {
                audit
                    .into_iter()
                    .map(|entry| {
                        let by = match (&entry.session_id, &entry.purpose) {
                            (Some(session), _) => format!("{} · session {}", host_name(&entry.host_id), short(&session.to_string())),
                            (None, Some(purpose)) => format!("{} · for {purpose}", host_name(&entry.host_id)),
                            (None, None) => host_name(&entry.host_id),
                        };
                        view! {
                            <li class="session">
                                <span class="task-text">
                                    <span class="session-title mono">{format!("{} · {}", entry.set, entry.name)}</span>
                                    <span class="task-line secondary-text">{by}</span>
                                </span>
                                <span class="caption secondary-text">{hub::ago(entry.at, now)}</span>
                            </li>
                        }
                    })
                    .collect_view()
                    .into_any()
            };
            view! {
                {empty}
                {cards}
                <section class="page-section">
                    <h2 class="section-heading">"Recent access"</h2>
                    <ul class="sessions card">{fetches}</ul>
                </section>
            }
            .into_any()
        }
    };
    let sheet = move || match editing.get() {
        Editing::None => None,
        Editing::NewSet => {
            Some(view! { <NewSet editing=editing busy=busy change=change /> }.into_any())
        }
        Editing::Secret { set, name } => Some(
            view! { <SecretEditor set=set name=name editing=editing busy=busy change=change /> }
                .into_any(),
        ),
    };
    view! {
        <div class="hub-secrets">
            <div class="page-actions">
                <p class="secondary-text">"Agents fetch secrets by name while they run; the hub keeps the values encrypted and never sends one to an app."</p>
                <button class="primary" data-action="new-set" on:click=move |_| editing.set(Editing::NewSet)>"New set…"</button>
            </div>
            {move || error.get().map(|e| view! { <p class="error" role="alert">{format!("That didn’t go through: {e}")}</p> })}
            {sheet}
            {sets}
        </div>
    }
}

/// The first eight characters of an id.
fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// A set: its secrets, Add secret, then the hub's machines, each a switch that grants it.
#[component]
fn SetCard(
    set: SecretSet,
    secrets: Vec<SecretInfo>,
    hosts: Vec<(HostId, String)>,
    editing: RwSignal<Editing>,
    busy: RwSignal<bool>,
    change: Callback<CommandBody>,
) -> impl IntoView {
    let now = Timestamp::now();
    let name = set.name.clone();
    let empty = secrets.is_empty();
    let rows = secrets
        .into_iter()
        .map(|secret| {
            let (set_name, secret_name) = (secret.set.clone(), secret.name.clone());
            let replace = {
                let (set, name) = (set_name.clone(), secret_name.clone());
                move |_| editing.set(Editing::Secret { set: set.clone(), name: Some(name.clone()) })
            };
            let delete = {
                let (set, name) = (set_name.clone(), secret_name.clone());
                move |_| change.run(CommandBody::DeleteSecret { set: set.clone(), name: name.clone(), assertion: None })
            };
            view! {
                <li class="session" data-secret=secret.name.clone()>
                    <span class="task-text">
                        <span class="session-title mono">{secret.name.clone()}</span>
                        <span class="task-line secondary-text">
                            {format!("{} · saved {}", secret.description, hub::ago(secret.updated_at, now))}
                        </span>
                    </span>
                    <button class="secondary small" disabled=move || busy.get() on:click=replace>"Replace value…"</button>
                    <button class="icon" title="Delete secret" aria-label=format!("Delete {}", secret.name)
                        disabled=move || busy.get() on:click=delete>"✕"</button>
                </li>
            }
        })
        .collect_view();
    let grants = if hosts.is_empty() {
        view! { <p class="check-row secondary-text">"No machine is linked to this hub yet"</p> }
            .into_any()
    } else {
        hosts
            .into_iter()
            .map(|(host_id, host_name)| {
                let granted = set.hosts.contains(&host_id);
                let set = set.name.clone();
                let attr = host_id.to_string();
                view! {
                    <label class="check-row" data-host=attr>
                        <input
                            type="checkbox"
                            prop:checked=granted
                            disabled=move || busy.get()
                            on:change=move |_| {
                                let (set, host_id) = (set.clone(), host_id.clone());
                                change.run(if granted {
                                    CommandBody::RevokeSecretSet { set, host_id, host_use: false, assertion: None }
                                } else {
                                    CommandBody::GrantSecretSet { set, host_id, host_use: false, assertion: None }
                                });
                            }
                        />
                        <span>{host_name}</span>
                    </label>
                }
            })
            .collect_view()
            .into_any()
    };
    let add = {
        let set = name.clone();
        move |_| {
            editing.set(Editing::Secret {
                set: set.clone(),
                name: None,
            })
        }
    };
    let delete_set = {
        let set = name.clone();
        move |_| {
            change.run(CommandBody::DeleteSecretSet {
                set: set.clone(),
                assertion: None,
            })
        }
    };
    view! {
        <section class="page-section secret-set" data-set=name.clone()>
            <div class="section-head">
                <h2 class="section-heading mono">{name.clone()}</h2>
                <span class="spacer"></span>
                <button class="secondary small" data-action="add-secret" disabled=move || busy.get() on:click=add>"Add secret…"</button>
                {empty.then(|| view! {
                    <button class="danger small" disabled=move || busy.get() on:click=delete_set.clone()>"Delete set"</button>
                })}
            </div>
            <ul class="sessions card">{rows}</ul>
            <p class="label">{format!("Machines that get {name}")}</p>
            <div class="check-list">{grants}</div>
        </section>
    }
}

/// Creates a set: its name, then Create set.
#[component]
fn NewSet(
    editing: RwSignal<Editing>,
    busy: RwSignal<bool>,
    change: Callback<CommandBody>,
) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let problem =
        move || name.with(|n| (!n.is_empty()).then(|| hub::set_name_problem(n)).flatten());
    view! {
        <form class="card padded sheet new-set" on:submit=move |ev| {
            ev.prevent_default();
            if problem().is_none() && !name.with(String::is_empty) {
                change.run(CommandBody::CreateSecretSet { set: name.get_untracked(), assertion: None });
            }
        }>
            <div class="section-head">
                <h2 class="sub-heading">"New set"</h2>
                <button type="button" class="secondary small" on:click=move |_| editing.set(Editing::None)>"Cancel"</button>
            </div>
            <label for="set-name">"Name"</label>
            <input id="set-name" class="mono" autocomplete="off" spellcheck="false" placeholder="prod"
                prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) />
            <p class="caption secondary-text">{move || problem().unwrap_or("Lowercase letters, digits and hyphens, such as prod or coingate-prod.")}</p>
            <div class="actions">
                <button class="primary" type="submit" data-action="create-set"
                    disabled=move || busy.get() || problem().is_some() || name.with(String::is_empty)>"Create set"</button>
            </div>
        </form>
    }
}

/// Adds a secret to a set or replaces one's value: its name, what it is for, and its value,
/// typed into a password field and gone once saved.
#[component]
fn SecretEditor(
    set: String,
    name: Option<String>,
    editing: RwSignal<Editing>,
    busy: RwSignal<bool>,
    change: Callback<CommandBody>,
) -> impl IntoView {
    let replacing = name.is_some();
    let typed = RwSignal::new(name.unwrap_or_default());
    let description = RwSignal::new(String::new());
    let value = RwSignal::new(String::new());
    let problem = move || {
        typed.with(|n| {
            (!n.is_empty())
                .then(|| hub::secret_name_problem(n))
                .flatten()
        })
    };
    let ready = move || {
        problem().is_none()
            && typed.with(|n| !n.is_empty())
            && description.with(|d| !d.trim().is_empty() && !d.contains('\n'))
            && value.with(|v| SecretValue::new(v.clone()).is_some())
    };
    let title = if replacing {
        "Replace value"
    } else {
        "Add secret"
    };
    let subtitle = format!("In {set}");
    view! {
        <form class="card padded sheet secret-editor" on:submit=move |ev| {
            ev.prevent_default();
            if !ready() { return; }
            let Some(secret) = SecretValue::new(value.get_untracked()) else { return };
            value.set(String::new());
            change.run(CommandBody::PutSecret {
                set: set.clone(),
                name: typed.get_untracked(),
                description: description.get_untracked().trim().to_owned(),
                value: secret,
                assertion: None,
            });
        }>
            <div class="section-head">
                <div>
                    <h2 class="sub-heading">{title}</h2>
                    <p class="caption secondary-text">{subtitle}</p>
                </div>
                <button type="button" class="secondary small" on:click=move |_| editing.set(Editing::None)>"Cancel"</button>
            </div>
            <label for="secret-name">"Name"</label>
            <input id="secret-name" class="mono" autocomplete="off" spellcheck="false" placeholder="API_KEY"
                readonly=replacing
                prop:value=move || typed.get() on:input=move |ev| typed.set(event_target_value(&ev)) />
            <p class="caption secondary-text">{move || problem().unwrap_or("As an environment variable: A–Z, 0–9 and _, such as API_KEY.")}</p>
            <label for="secret-description">"Description"</label>
            <input id="secret-description" autocomplete="off" placeholder="What it is for, such as deploys to staging"
                prop:value=move || description.get() on:input=move |ev| description.set(event_target_value(&ev)) />
            <p class="caption secondary-text">"Agents read it to pick the right secret."</p>
            <label for="secret-value">"Value"</label>
            <input id="secret-value" class="mono" type="password" autocomplete="off"
                prop:value=move || value.get() on:input=move |ev| value.set(event_target_value(&ev)) />
            <p class="caption secondary-text">"Hidden once saved. To change it later, replace it."</p>
            <div class="actions">
                <button class="primary" type="submit" data-action="save-secret" disabled=move || busy.get() || !ready()>{title}</button>
            </div>
        </form>
    }
}

/// A hub's provider logins, for its owners: each with its provider, email and state, shared by
/// every machine on the hub; Add login; and per login Rename, Use only as fallback, Sign in
/// again and Delete.
// screen: hub-logins
#[component]
fn HubLogins(ctx: Ctx, host_id: HostId) -> impl IntoView {
    let logins = RwSignal::new(Load::<Vec<ProviderLogin>>::Asking);
    let error = RwSignal::new(None::<String>);
    // The login being added (`None` inside) or signed in again; closed when absent.
    let adding = RwSignal::new(None::<Option<ProviderLogin>>);
    let renaming = RwSignal::new(None::<String>);
    let deleting = RwSignal::new(None::<String>);
    let client = ctx.client.clone();
    let send = {
        let (client, host_id) = (client.clone(), host_id.clone());
        Callback::new(move |command: CommandBody| {
            let (client, host_id) = (client.clone(), host_id.clone());
            let listing = matches!(command, CommandBody::ListProviderLogins);
            spawn_local(async move {
                match ask(&client, host_id.clone(), command).await {
                    Ok(CommandResult::ProviderLogins { logins: listed }) => {
                        logins.set(Load::Loaded(listed));
                        error.set(None);
                    }
                    Ok(_) => {
                        // Applied: list them again.
                        if let Ok(CommandResult::ProviderLogins { logins: listed }) =
                            ask(&client, host_id, CommandBody::ListProviderLogins).await
                        {
                            logins.set(Load::Loaded(listed));
                        }
                    }
                    Err(err) if listing && !matches!(logins.get_untracked(), Load::Loaded(_)) => {
                        logins.set(Load::Failed(err))
                    }
                    Err(err) => error.set(Some(err)),
                }
            });
        })
    };
    send.run(CommandBody::ListProviderLogins);
    let hub_name = {
        let machine = watch(&ctx, host_id.clone());
        Memo::new(move |_| machine.with(|m| m.as_ref().map(|m| m.name.clone()).unwrap_or_default()))
    };
    let rows = move || {
        match logins.get() {
        Load::Asking => view! { <p class="secondary-text">"Reading the logins…"</p> }.into_any(),
        Load::Failed(why) => view! {
            <p class="error" role="alert">{format!("Couldn’t list the hub’s logins: {why}")}</p>
        }
        .into_any(),
        Load::Loaded(list) if list.is_empty() => view! {
            <div class="empty-state">
                <p class="empty">"No logins yet"</p>
                <p class="secondary-text">{format!("Add a Claude or Codex login, and every machine on {} can run sessions on it.", hub_name.get())}</p>
            </div>
        }
        .into_any(),
        Load::Loaded(list) => {
            let rows = list
                .into_iter()
                .map(|login| view! { <LoginLine login=login send=send adding=adding renaming=renaming deleting=deleting /> })
                .collect_view();
            view! { <ul class="sessions card hub-logins">{rows}</ul> }.into_any()
        }
    }
    };
    let sheet = {
        let (ctx, host_id) = (ctx.clone(), host_id.clone());
        move || {
            adding.get().map(|again| {
                view! {
                    <AddLogin
                        ctx=ctx.clone()
                        host_id=host_id.clone()
                        hub_name=hub_name.get_untracked()
                        again=again
                        done=Callback::new(move |listed: Option<Vec<ProviderLogin>>| {
                            adding.set(None);
                            if let Some(listed) = listed {
                                logins.set(Load::Loaded(listed));
                            }
                        })
                    />
                }
            })
        }
    };
    view! {
        <div class="hub-logins-tab">
            <div class="page-actions">
                <p class="secondary-text">
                    {move || format!("Logins the hub’s proxy holds: every machine on {} can run sessions on them. The proxy keeps their tokens; herder never sees them.", hub_name.get())}
                </p>
                <button class="primary" data-action="add-login" on:click=move |_| adding.set(Some(None))>"Add login"</button>
            </div>
            {sheet}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
            {rows}
        </div>
    }
}

/// A login of the hub's: its name, provider and state, with its actions.
#[component]
fn LoginLine(
    login: ProviderLogin,
    send: Callback<CommandBody>,
    adding: RwSignal<Option<Option<ProviderLogin>>>,
    renaming: RwSignal<Option<String>>,
    deleting: RwSignal<Option<String>>,
) -> impl IntoView {
    let title = hub::login_title(&login);
    let kind = hub::login_kind(&login);
    let state = hub::login_state(&login);
    let name = login.name.clone();
    let label = RwSignal::new(login.label.clone().unwrap_or_default());
    let is = {
        let name = name.clone();
        move |which: RwSignal<Option<String>>| which.with(|w| w.as_ref() == Some(&name))
    };
    let rename_open = {
        let is = is.clone();
        move || is(renaming)
    };
    let delete_open = {
        let is = is.clone();
        move || is(deleting)
    };
    let fallback = login.fallback;
    let again = login.clone();
    let rename_form = {
        let name = name.clone();
        move || {
            rename_open().then(|| {
                let name = name.clone();
                view! {
                    <form class="inline-add" on:submit=move |ev| {
                        ev.prevent_default();
                        renaming.set(None);
                        send.run(CommandBody::SetProviderLogin { name: name.clone(), label: Some(label.get_untracked().trim().to_owned()), fallback: None });
                    }>
                        <input aria-label="Name" placeholder="Leave empty to go by the email"
                            prop:value=move || label.get() on:input=move |ev| label.set(event_target_value(&ev)) />
                        <button class="secondary small" type="button" on:click=move |_| renaming.set(None)>"Cancel"</button>
                        <button class="primary small" type="submit">"Rename"</button>
                    </form>
                }
            })
        }
    };
    let delete_confirm = {
        let (name, title) = (name.clone(), title.clone());
        move || {
            delete_open().then(|| {
                let name = name.clone();
                view! {
                    <div class="confirm" role="alertdialog">
                        <p>{format!("Delete {title} from the hub? Every machine on it loses this login, and the proxy drops its tokens. Sign in again to add it back.")}</p>
                        <div class="actions">
                            <button class="secondary" on:click=move |_| deleting.set(None)>"Cancel"</button>
                            <button class="danger" on:click=move |_| {
                                deleting.set(None);
                                send.run(CommandBody::RemoveProviderLogin { name: name.clone() });
                            }>"Delete"</button>
                        </div>
                    </div>
                }
            })
        }
    };
    let (rename_name, delete_name, fallback_name) = (name.clone(), name.clone(), name.clone());
    view! {
        <li class="login-item" data-login=name.clone()>
            <div class="session">
                <span class=if state.is_some() { "glyph needs-you" } else { "glyph idle" } aria-hidden="true"></span>
                <span class="task-text">
                    <span class="session-title">{title.clone()}</span>
                    <span class="task-line secondary-text">{kind}</span>
                    {state.map(|state| view! { <span class="task-line status">{state}</span> })}
                </span>
                <span class="row-actions">
                <label class="fallback" title="Machines pick it only while every other login of its provider is unavailable">
                    <input type="checkbox" prop:checked=fallback on:change=move |_| send.run(CommandBody::SetProviderLogin {
                        name: fallback_name.clone(), label: None, fallback: Some(!fallback),
                    }) />
                    <span class="caption">"Only as fallback"</span>
                </label>
                <button class="secondary small" on:click=move |_| renaming.set(Some(rename_name.clone()))>"Rename…"</button>
                <button class="secondary small" on:click=move |_| adding.set(Some(Some(again.clone())))>"Sign in again…"</button>
                <button class="icon" title="Delete from the hub" aria-label=format!("Delete {title}")
                    on:click=move |_| deleting.set(Some(delete_name.clone()))>"✕"</button>
                </span>
            </div>
            {rename_form}
            {delete_confirm}
        </li>
    }
}

/// Where adding a login stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Picking the provider.
    Pick,
    /// The proxy started it: the URL to sign in at.
    Started { login_id: String, url: String },
}

/// Adds a login to the hub in two steps: pick a provider and continue, then sign in in a new
/// tab and paste the address it ended on. Or signs a login in again, as the same account.
// screen: add-provider-login
#[component]
fn AddLogin(
    ctx: Ctx,
    host_id: HostId,
    hub_name: String,
    again: Option<ProviderLogin>,
    done: Callback<Option<Vec<ProviderLogin>>>,
) -> impl IntoView {
    let provider = RwSignal::new(
        again
            .as_ref()
            .map_or(Provider::Claude, |l| l.provider.clone()),
    );
    let step = RwSignal::new(Step::Pick);
    let pasted = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let sending = RwSignal::new(false);
    let client = ctx.client.clone();
    let again_name = again.as_ref().map(|l| l.name.clone());
    let start = {
        let (client, host_id) = (client.clone(), host_id.clone());
        move || {
            let (client, host_id, name) = (client.clone(), host_id.clone(), again_name.clone());
            sending.set(true);
            error.set(None);
            spawn_local(async move {
                let started = ask(
                    &client,
                    host_id,
                    CommandBody::StartProviderLogin {
                        provider: provider.get_untracked(),
                        name,
                    },
                )
                .await;
                sending.set(false);
                match started {
                    Ok(CommandResult::ProviderLoginStarted { login_id, url }) => {
                        step.set(Step::Started { login_id, url })
                    }
                    Ok(_) => error.set(Some("the hub did not start the sign-in".to_owned())),
                    Err(err) => error.set(Some(err)),
                }
            });
        }
    };
    let finish = {
        let (client, host_id) = (client.clone(), host_id.clone());
        move || {
            let Step::Started { login_id, .. } = step.get_untracked() else {
                return;
            };
            let redirect_url = pasted.get_untracked().trim().to_owned();
            if redirect_url.is_empty() {
                return;
            }
            let (client, host_id) = (client.clone(), host_id.clone());
            sending.set(true);
            error.set(None);
            spawn_local(async move {
                let completed = ask(
                    &client,
                    host_id,
                    CommandBody::CompleteProviderLogin {
                        login_id,
                        redirect_url,
                    },
                )
                .await;
                sending.set(false);
                match completed {
                    Ok(CommandResult::ProviderLogins { logins }) => done.run(Some(logins)),
                    Ok(_) => done.run(None),
                    Err(err) => error.set(Some(err)),
                }
            });
        }
    };
    let cancel = move |_| {
        if let Step::Started { login_id, .. } = step.get_untracked() {
            let (client, host_id) = (client.clone(), host_id.clone());
            spawn_local(async move {
                let _ = ask(
                    &client,
                    host_id,
                    CommandBody::CancelProviderLogin { login_id },
                )
                .await;
            });
        }
        done.run(None);
    };
    let title = if again.is_some() {
        "Sign in again"
    } else {
        "Add a login"
    };
    let who = again.as_ref().map_or_else(
        || "In the new tab, sign in as the account to add.".to_owned(),
        |login| {
            format!(
                "In the new tab, sign in as {}; another account is refused.",
                login
                    .email
                    .clone()
                    .unwrap_or_else(|| "the login’s own account".to_owned())
            )
        },
    );
    let place = if again.is_some() {
        format!("It stays the same login on every machine on {hub_name}.")
    } else {
        format!("Every machine on {hub_name} can use it.")
    };
    let picking = again.is_none();
    let body = move || match step.get() {
        Step::Pick => {
            let start = start.clone();
            let options = hub::LOGIN_PROVIDERS
                .iter()
                .map(|p| {
                    let selected = *p == provider.get_untracked();
                    view! { <option value=p.as_str().to_owned() selected=selected>{provider_name(p)}</option> }
                })
                .collect_view();
            view! {
                <label for="login-provider">"Provider"</label>
                <select id="login-provider" disabled=!picking
                    on:change=move |ev| provider.set(Provider::from(event_target_value(&ev)))>
                    {options}
                </select>
                <p class="caption secondary-text">"The hub’s proxy signs in to the provider and keeps the login’s tokens; herder never sees them."</p>
                <div class="actions">
                    <button class="primary" data-action="start-login" disabled=move || sending.get() on:click=move |_| start()>
                        {move || if sending.get() { "Starting…" } else { "Continue" }}
                    </button>
                </div>
            }
            .into_any()
        }
        Step::Started { url, .. } => {
            let finish = finish.clone();
            view! {
                <p class="label">"1. Sign in"</p>
                <a class="login-link" href=url.clone() target="_blank" rel="noopener noreferrer" data-action="open-sign-in">"Open the sign-in page"</a>
                <p class="caption secondary-text">{who.clone()}</p>
                <label class="label" for="login-redirect">"2. Paste the address it ended on"</label>
                <input id="login-redirect" class="mono" autocomplete="off" spellcheck="false"
                    placeholder="http://localhost:54545/callback?code=…"
                    prop:value=move || pasted.get() on:input=move |ev| pasted.set(event_target_value(&ev)) />
                <p class="caption secondary-text">"The provider then opens a localhost page that doesn’t load. Copy its whole address from the address bar."</p>
                <div class="actions">
                    <button class="primary" data-action="finish-login"
                        disabled=move || sending.get() || pasted.with(|p| p.trim().is_empty())
                        on:click=move |_| finish()>
                        {move || if sending.get() { "Adding…" } else if picking { "Add login" } else { "Sign in again" }}
                    </button>
                </div>
                <p class="caption secondary-text">"The sign-in link works for 5 minutes."</p>
            }
            .into_any()
        }
    };
    view! {
        <div class="card padded sheet add-login">
            <div class="section-head">
                <div>
                    <h2 class="sub-heading">{title}</h2>
                    <p class="caption secondary-text">{place}</p>
                </div>
                <button type="button" class="secondary small" on:click=cancel>"Cancel"</button>
            </div>
            {body}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </div>
    }
}
