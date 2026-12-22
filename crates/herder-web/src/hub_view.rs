//! The Hub (`Hub`), as the apps': what needs you, each with the button that deals with it;
//! each hub with the machines that sync to it and the machines of yours this browser is not
//! signed in to yet, then the machines that sync to none; the updates that are out; and your
//! devices. A hub's page and a machine's are a click away.

use std::collections::BTreeMap;

use herder_client_core::{ConnectionState, FleetMachine};
use herder_protocol::{CommandBody, CommandResult, HostId, PersonInfo, UpdateWhen};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::hub::{self, Device, Fix, HubEntry, MachineRow, Problem, Structure};
use crate::sign_in;

/// Where the Hub's rows lead.
#[derive(Clone, Copy)]
pub struct HubLinks {
    /// A hub's page.
    pub hub: Callback<HostId>,
    /// A machine's page.
    pub machine: Callback<HostId>,
    /// Providers, where logins and CLI updates run.
    pub providers: Callback<()>,
}

/// The Hub.
// screen: hub
#[component]
pub fn Hub(ctx: Ctx, links: HubLinks) -> impl IntoView {
    let machines = ctx.machines;
    let structure = Memo::new(move |_| machines.with(|m| Structure::new(m)));
    let people = RwSignal::new(BTreeMap::<HostId, Vec<PersonInfo>>::new());
    // Each connected machine that knows this browser as a person is asked for its people once
    // per connection, for your devices.
    let connected = Memo::new(move |_| {
        machines.with(|m| {
            m.iter()
                .filter(|m| m.connection == ConnectionState::Connected && m.person_id.is_some())
                .map(|m| m.host_id.clone())
                .collect::<Vec<_>>()
        })
    });
    let asked = StoredValue::new(Vec::<HostId>::new());
    let client = ctx.client.clone();
    Effect::new(move |_| {
        let now = connected.get();
        asked.update_value(|asked| asked.retain(|host| now.contains(host)));
        for host_id in now {
            if asked.with_value(|asked| asked.contains(&host_id)) {
                continue;
            }
            asked.update_value(|asked| asked.push(host_id.clone()));
            let client = client.clone();
            spawn_local(async move {
                if let Ok(CommandResult::People { people: listed }) =
                    client.send(host_id.clone(), CommandBody::ListPeople).await
                {
                    people.update(|people| {
                        people.insert(host_id, listed);
                    });
                }
            });
        }
    });
    let devices =
        Memo::new(move |_| people.with(|people| machines.with(|m| hub::devices(m, people))));
    let problems = Memo::new(move |_| devices.with(|d| machines.with(|m| hub::found(m, d))));
    let status = move || problems.with(|p| hub::status(p));
    let card_ctx = ctx.clone();
    let hubs = move || {
        structure
            .get()
            .hubs
            .into_iter()
            .map(|entry| view! { <HubCard ctx=card_ctx.clone() entry=entry links=links /> })
            .collect_view()
    };
    let others = move || {
        let others = structure.get().others;
        (!others.is_empty()).then(|| {
            let heading = if structure.with(|s| s.hubs.is_empty()) {
                "Machines"
            } else {
                "Not on a hub"
            };
            view! {
                <section class="page-section other-machines">
                    <h2 class="section-heading">{heading}</h2>
                    <ul class="sessions card">
                        {others.into_iter().map(|row| view! { <MachineLine row=row open=links.machine /> }).collect_view()}
                    </ul>
                </section>
            }
        })
    };
    view! {
        <div class="hub-view">
            <p class="secondary-text hub-status">{status}</p>
            <NeedsYou ctx=ctx.clone() problems=problems links=links />
            {hubs}
            {others}
            <Updates ctx=ctx.clone() problems=problems links=links />
            <Devices devices=devices />
        </div>
    }
}

/// Runs a problem's fix: what it sends, or where it leads.
fn fix(ctx: &Ctx, links: HubLinks, fix: &Fix, error: RwSignal<Option<String>>) {
    let commands: Vec<(HostId, CommandBody)> = match fix {
        Fix::SignIn | Fix::UpdateClis => {
            links.providers.run(());
            return;
        }
        Fix::Elsewhere => return,
        Fix::InstallDeveloperTools { host_id } => {
            vec![(host_id.clone(), CommandBody::InstallDeveloperTools)]
        }
        Fix::UseHubAccounts { host_id } => vec![(host_id.clone(), CommandBody::UseHubAccounts)],
        Fix::UpdateHerder(hosts) => hosts
            .iter()
            .map(|host| {
                (
                    host.clone(),
                    CommandBody::UpdateDaemon {
                        when: UpdateWhen::Idle,
                    },
                )
            })
            .collect(),
    };
    let client = ctx.client.clone();
    error.set(None);
    spawn_local(async move {
        for (host_id, command) in commands {
            if let Err(err) = client.send(host_id, command).await {
                error.set(Some(err.to_string()));
            }
        }
    });
}

/// The top of the Hub: each thing that needs you as a callout, with the button that fixes it.
/// Removing a machine's accounts its hub provides asks first.
// screen: needs-you
#[component]
fn NeedsYou(ctx: Ctx, problems: Memo<Vec<Problem>>, links: HubLinks) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let confirming = RwSignal::new(None::<String>);
    let shown = move || {
        problems
            .get()
            .into_iter()
            .filter(|p| !p.suggestion)
            .map(|problem| {
                let ctx = ctx.clone();
                let id = problem.id.clone();
                let asks = matches!(problem.fix, Fix::UseHubAccounts { .. });
                let wanted = problem.fix.clone();
                let button = (!problem.action.is_empty()).then(|| {
                    let id = id.clone();
                    let (ctx, wanted) = (ctx.clone(), wanted.clone());
                    view! {
                        <button class="secondary small" on:click=move |_| {
                            if asks { confirming.set(Some(id.clone())) } else { fix(&ctx, links, &wanted, error) }
                        }>{problem.action.clone()}</button>
                    }
                });
                let confirm = {
                    let id = id.clone();
                    move || {
                        (confirming.get().as_ref() == Some(&id)).then(|| {
                            let (ctx, wanted) = (ctx.clone(), wanted.clone());
                            view! {
                                <div class="confirm" role="alertdialog">
                                    <p>"New sessions on this machine use the hub’s logins instead. Running sessions keep going, and each CLI’s own login stays on its disk, so adding it again is instant."</p>
                                    <div class="actions">
                                        <button class="secondary" on:click=move |_| confirming.set(None)>"Cancel"</button>
                                        <button class="danger" on:click=move |_| {
                                            confirming.set(None);
                                            fix(&ctx, links, &wanted, error);
                                        }>"Remove"</button>
                                    </div>
                                </div>
                            }
                        })
                    }
                };
                view! {
                    <div class="callout warning" role="status" data-problem=id>
                        <div class="callout-text">
                            <p class="callout-title">{problem.title.clone()}</p>
                            <p class="caption secondary-text">{problem.detail.clone()}</p>
                        </div>
                        {button}
                    </div>
                    {confirm}
                }
            })
            .collect_view()
    };
    view! {
        <Show when=move || problems.with(|p| p.iter().any(|p| !p.suggestion))>
            <section class="page-section needs-you">
                <h2 class="section-heading">"Needs you"</h2>
                {shown.clone()}
                {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
            </section>
        </Show>
    }
}

/// A hub: its name, how this browser reaches it and what it keeps, then the machines that sync
/// to it, then the ones of yours this browser is not signed in to.
#[component]
fn HubCard(ctx: Ctx, entry: HubEntry, links: HubLinks) -> impl IntoView {
    let host_id = entry.host_id.clone();
    let attr = host_id.to_string();
    let open = links.hub;
    let machines = entry
        .machines
        .into_iter()
        .map(|row| view! { <MachineLine row=row open=links.machine /> })
        .collect_view();
    let unsigned = entry
        .unsigned
        .into_iter()
        .map(|target| view! { <UnsignedLine ctx=ctx.clone() target=target /> })
        .collect_view();
    let role = if entry.owner {
        ""
    } else {
        " · You’re a member"
    };
    view! {
        <section class="page-section hub-entry" data-host=attr>
            <h2 class="section-heading">"Hub"</h2>
            <ul class="sessions card">
                <li class="session">
                    <button class="task-row" data-action="open-hub" on:click=move |_| open.run(host_id.clone())>
                        <span class=if entry.connected { "reach online" } else { "reach offline" } aria-hidden="true"></span>
                        <span class="task-text">
                            <span class="session-title">{entry.name.clone()}</span>
                            <span class="task-line secondary-text">{format!("{}{role} · {}", entry.state, entry.keeps)}</span>
                        </span>
                        <span class="chevron" aria-hidden="true">"›"</span>
                    </button>
                </li>
                {machines}
                {unsigned}
            </ul>
        </section>
    }
}

/// A machine that runs sessions: how it stands, and how many sessions run there.
#[component]
fn MachineLine(row: MachineRow, open: Callback<HostId>) -> impl IntoView {
    let host_id = row.host_id.clone();
    let mut line = vec![row.reach.clone()];
    if row.member {
        line.push("Member".to_owned());
    }
    if row.running > 0 {
        line.push(format!("{} running", row.running));
    }
    view! {
        <li class="session machine-line" data-host=row.host_id.to_string()>
            <button class="task-row" on:click=move |_| open.run(host_id.clone())>
                <span class=if row.online { "reach online" } else { "reach offline" } aria-hidden="true"></span>
                <span class="task-text">
                    <span class="session-title">{row.name.clone()}</span>
                    <span class="task-line secondary-text">{line.join(" · ")}</span>
                </span>
                <span class="chevron" aria-hidden="true">"›"</span>
            </button>
        </li>
    }
}

/// A machine of yours the hub lists that this browser is not signed in to, with Sign in, which
/// signs in with your passkey through the hub.
// screen: machines-unsigned
#[component]
fn UnsignedLine(ctx: Ctx, target: FleetMachine) -> impl IntoView {
    let name = target
        .name
        .clone()
        .unwrap_or_else(|| "A machine".to_owned());
    let signing = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let sign = move |_| {
        let (ctx, target) = (ctx.clone(), target.clone());
        signing.set(true);
        error.set(None);
        spawn_local(async move {
            if let Err(err) = sign_in::with_passkey(&ctx, vec![target], Vec::new()).await {
                error.set(Some(err));
            }
            signing.set(false);
        });
    };
    view! {
        <li class="session machine-line unsigned">
            <span class="reach connecting" aria-hidden="true"></span>
            <span class="task-text">
                <span class="session-title">{name}</span>
                <span class="task-line secondary-text">
                    {move || error.get().unwrap_or_else(|| "Not signed in on this browser".to_owned())}
                </span>
            </span>
            <button class="secondary small" data-action="sign-in-machine" disabled=move || signing.get() on:click=sign>
                {move || if signing.get() { "Signing in…" } else { "Sign in" }}
            </button>
        </li>
    }
}

/// The updates that are out, a row each with its button: a newer herder, newer provider CLIs.
/// Nothing here needs you.
// screen: updates
#[component]
fn Updates(ctx: Ctx, problems: Memo<Vec<Problem>>, links: HubLinks) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let started = RwSignal::new(Vec::<String>::new());
    let rows = move || {
        problems
            .get()
            .into_iter()
            .filter(|p| p.suggestion)
            .map(|update| {
                let ctx = ctx.clone();
                let wanted = update.fix.clone();
                let id = update.id.clone();
                let done = {
                    let id = id.clone();
                    move || started.with(|s| s.contains(&id))
                };
                let disabled = done.clone();
                let attr = id.clone();
                view! {
                    <li class="session" data-update=attr>
                        <span class="task-text">
                            <span class="session-title">{update.title.clone()}</span>
                            <span class="task-line secondary-text">{update.detail.clone()}</span>
                        </span>
                        <button class="secondary small" disabled=disabled on:click=move |_| {
                            if matches!(wanted, Fix::UpdateHerder(_)) {
                                started.update(|s| s.push(id.clone()));
                            }
                            fix(&ctx, links, &wanted, error);
                        }>
                            {move || if done() { "Updating…".to_owned() } else { update.action.clone() }}
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <Show when=move || problems.with(|p| p.iter().any(|p| p.suggestion))>
            <section class="page-section updates">
                <h2 class="section-heading">"Updates"</h2>
                <ul class="sessions card">{rows.clone()}</ul>
                {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
            </section>
        </Show>
    }
}

/// Your devices: a row per kind of app signed in as you, the browsers marked, each with how
/// many machines it is on. Each browser is a device of its own.
// screen: devices
#[component]
fn Devices(devices: Memo<Vec<Device>>) -> impl IntoView {
    let rows = move || {
        devices
            .get()
            .into_iter()
            .map(|device| {
                view! {
                    <li class="session">
                        <span class="task-text">
                            <span class="session-title">{device.name()}</span>
                            <span class="task-line secondary-text">{device.summary()}</span>
                        </span>
                        {device.current().then(|| view! { <span class="tag">"This browser"</span> })}
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <Show when=move || devices.with(|d| !d.is_empty())>
            <section class="page-section devices">
                <h2 class="section-heading">"Your devices"</h2>
                <ul class="sessions card">{rows}</ul>
            </section>
        </Show>
    }
}
