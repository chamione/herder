//! A machine's page (`MachinePage`), under its sessions: its herder version and Update, how
//! this browser reaches it, its round trips, how many turns it runs at once, its public
//! addresses and its hub work. What an owner changes is the owner's alone: a member sees it
//! read-only, and the machine refuses it anyway.

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    CommandBody, CommandResult, HostId, HubWorkSettings, MAX_TURNS_LIMIT, Role, Timestamp,
    UpdateWhen,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::machine::{self, MODES};

/// What a machine said when asked, or why it did not.
#[derive(Clone, Debug, PartialEq)]
enum Asked<T> {
    Asking,
    Answered(T),
    Failed(String),
}

/// How many round trips the bars show.
const TRIPS: usize = 40;

/// The machine `host_id` as the client last listed it, while this browser is signed in to it.
pub fn watch(ctx: &Ctx, host_id: HostId) -> Memo<Option<Machine>> {
    let machines = ctx.machines;
    Memo::new(move |_| {
        machines.with(|machines| machines.iter().find(|m| m.host_id == host_id).cloned())
    })
}

/// A machine's page: its sections, each a card. A machine this browser reaches only through
/// its hub has none: it is not signed in there.
// screen: machine-page
#[component]
pub fn MachinePage(ctx: Ctx, host_id: HostId) -> impl IntoView {
    let machine = watch(&ctx, host_id.clone());
    // What decides the sections, so that a round trip redraws none of them.
    let shape = Memo::new(move |_| {
        machine.with(|m| {
            m.as_ref().map(|m| {
                (
                    !m.hosts.is_empty(),
                    m.role == Some(Role::Owner),
                    m.connection == ConnectionState::Connected,
                )
            })
        })
    });
    move || {
        shape.get().map(|(hub, owner, connected)| {
            let (ctx, host_id) = (ctx.clone(), host_id.clone());
            let turns = (!hub).then(|| view! { <TurnLimit ctx=ctx.clone() machine=machine /> });
            // A machine says its settings and hub work to its owners only.
            let public = (owner && connected)
                .then(|| view! { <PublicAddresses ctx=ctx.clone() host_id=host_id.clone() /> });
            let hub_work = (owner && connected && !hub)
                .then(|| view! { <HubWork ctx=ctx.clone() host_id=host_id.clone() /> });
            let member = (!owner).then(|| {
                view! {
                    <p class="footnote">"You’re a member here: its owners change its settings."</p>
                }
            });
            view! {
                <div class="machine-page" data-host=host_id.to_string()>
                    <HerderUpdate ctx=ctx.clone() machine=machine />
                    <ConnectionCard ctx=ctx.clone() machine=machine />
                    <LinkQuality machine=machine />
                    {turns}
                    {public}
                    {hub_work}
                    {member}
                </div>
            }
        })
    }
}

/// A section of the page: a heading, a caption, and its card.
#[component]
fn Section(
    title: &'static str,
    #[prop(optional)] caption: Option<&'static str>,
    #[prop(optional)] class: &'static str,
    children: Children,
) -> impl IntoView {
    view! {
        <section class=format!("page-section {class}")>
            <h2 class="section-heading">{title}</h2>
            {caption.map(|caption| view! { <p class="caption secondary-text">{caption}</p> })}
            <div class="card padded">{children()}</div>
        </section>
    }
}

/// The machine's herder version, and Update for owners: the latest release, then a restart.
/// With turns running it asks first: when idle, or now, which ends them. A machine too old to
/// update from here gets the command to run there once.
// screen: herder-update
#[component]
fn HerderUpdate(ctx: Ctx, machine: Memo<Option<Machine>>) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let asking = RwSignal::new(false);
    let started = RwSignal::new(false);
    let update = Callback::new(move |when: UpdateWhen| {
        let Some(host_id) = machine.with_untracked(|m| m.as_ref().map(|m| m.host_id.clone()))
        else {
            return;
        };
        let client = ctx.client.clone();
        asking.set(false);
        error.set(None);
        started.set(true);
        spawn_local(async move {
            if let Err(err) = client
                .send(host_id, CommandBody::UpdateDaemon { when })
                .await
            {
                started.set(false);
                error.set(Some(err.to_string()));
            }
        });
    });
    let shown = Memo::new(move |_| {
        machine.with(|m| {
            m.as_ref().map(|m| {
                (
                    m.name.clone(),
                    m.herder_version.clone(),
                    m.update.clone(),
                    m.resources.as_ref().map_or(0, |r| r.running_turns),
                    m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected,
                )
            })
        })
    });
    let body = move || {
        let (name, version, update_stage, running, can) = shown.get()?;
        let stage = machine::update_text(update_stage.as_ref());
        let underway =
            machine::updating(update_stage.as_ref()) || (started.get() && update_stage.is_none());
        let action = match &version {
            None => view! {
                <p class="secondary-text">
                    "Run " <code>"herder update"</code> {format!(" on {name} once to update herder there; after that it updates from here.")}
                </p>
            }
            .into_any(),
            Some(_) if !can => ().into_any(),
            Some(_) => view! {
                <button
                    class="secondary"
                    data-action="update"
                    disabled=underway
                    on:click=move |_| if running == 0 { update.run(UpdateWhen::Idle) } else { asking.set(true) }
                >
                    {if underway { "Updating…" } else { "Update" }}
                </button>
            }
            .into_any(),
        };
        let ask = move || {
            asking.get().then(|| {
                let turns = if running == 1 {
                    "the running turn".to_owned()
                } else {
                    format!("the {running} running turns")
                };
                view! {
                    <div class="confirm" role="alertdialog">
                        <p>{format!("Updating restarts herder. Now ends {turns}; when idle waits for them to finish and starts no new turn meanwhile.")}</p>
                        <div class="actions">
                            <button class="secondary" on:click=move |_| asking.set(false)>"Cancel"</button>
                            <button class="secondary" on:click=move |_| update.run(UpdateWhen::Now)>"Update now"</button>
                            <button class="primary" on:click=move |_| update.run(UpdateWhen::Idle)>"Update when idle"</button>
                        </div>
                    </div>
                }
            })
        };
        Some(view! {
            <div class="kv-row">
                <span class="kv-label secondary-text">"herder"</span>
                <span class="kv-value mono">{version.unwrap_or_else(|| "Unknown".to_owned())}</span>
                {action}
            </div>
            {stage.map(|stage| view! { <p class="status">{stage}</p> })}
            {ask}
        }
        .into_any())
    };
    view! {
        <Section title="herder" class="herder-update">
            {body}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </Section>
    }
}

/// How this browser reaches the machine: its route, round trip, how long it has been up,
/// reconnects and why it is offline; then its addresses, tried first to last, each one
/// removable, and one to add.
// screen: connection-card
#[component]
fn ConnectionCard(ctx: Ctx, machine: Memo<Option<Machine>>) -> impl IntoView {
    let machines = ctx.machines;
    let error = RwSignal::new(None::<String>);
    let typed = RwSignal::new(String::new());
    let client = ctx.client.clone();
    let save = Callback::new(move |addresses: Vec<String>| {
        let Some(host_id) = machine.with_untracked(|m| m.as_ref().map(|m| m.host_id.clone()))
        else {
            return;
        };
        match client.set_addresses(host_id, addresses) {
            Ok(()) => {
                error.set(None);
                typed.set(String::new());
            }
            Err(err) => error.set(Some(err.to_string())),
        }
    });
    let rows = move || {
        let m = machine.get()?;
        let rows = machines.with(|all| machine::connection_rows(&m, all, Timestamp::now()));
        if rows.is_empty() {
            return Some(view! { <p class="secondary-text">"Not connected yet"</p> }.into_any());
        }
        Some(
            rows.into_iter()
                .map(|(label, value, mono)| {
                    view! {
                        <div class="kv-row">
                            <span class="kv-label secondary-text">{label}</span>
                            <span class="kv-value" class:mono=mono>{value}</span>
                        </div>
                    }
                })
                .collect_view()
                .into_any(),
        )
    };
    // The addresses and the one in use: the list redraws only when they change.
    let listed = Memo::new(move |_| {
        machine.with(|m| {
            m.as_ref().map(|m| {
                let in_use = (m.connection == ConnectionState::Connected)
                    .then(|| m.address.clone())
                    .flatten();
                (m.addresses.clone(), in_use)
            })
        })
    });
    let addresses = move || {
        let (all, in_use) = listed.get()?;
        let lines = all
            .iter()
            .enumerate()
            .map(|(at, address)| {
                let label = machines.with(|ms| machine::address_label(address, ms));
                let used = in_use.as_ref() == Some(address);
                let reaches = machine::browser_reaches(address);
                let kept: Vec<String> = all.iter().filter(|a| *a != address).cloned().collect();
                let mut raised = all.clone();
                if at > 0 {
                    raised.swap(at, at - 1);
                }
                let only = all.len() == 1;
                view! {
                    <li class="address-line">
                        <span class="secondary-text">{at + 1}</span>
                        <span class="mono address">{label}</span>
                        {used.then(|| view! { <span class="tag success">"In use"</span> })}
                        {(!reaches).then(|| view! {
                            <span class="tag" title="A browser reaches a machine only through a wss:// tunnel or a hub">"Not from a browser"</span>
                        })}
                        <span class="spacer"></span>
                        <button class="icon" title="Move up" aria-label="Move up" disabled=at == 0
                            on:click=move |_| save.run(raised.clone())>"↑"</button>
                        <button class="icon" title="Remove" aria-label="Remove" disabled=only
                            on:click=move |_| save.run(kept.clone())>"✕"</button>
                    </li>
                }
            })
            .collect_view();
        let add = move |_| {
            let text = typed.get_untracked().trim().to_owned();
            if text.is_empty() {
                return;
            }
            let mut wanted = machine
                .with_untracked(|m| m.as_ref().map(|m| m.addresses.clone()))
                .unwrap_or_default();
            wanted.push(text);
            save.run(wanted);
        };
        Some(view! {
            <h3 class="sub-heading">"Addresses"</h3>
            <p class="caption secondary-text">
                "Tried first to last: each gets a head start over the ones below it, so the first that answers wins. A browser uses only a tunnel’s wss:// address or a route through a hub."
            </p>
            <ol class="addresses">{lines}</ol>
            <form class="inline-add" on:submit=move |ev| { ev.prevent_default(); add(()); }>
                <input
                    class="mono"
                    name="address"
                    placeholder="wss://box.example.com"
                    aria-label="Add an address"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || typed.get()
                    on:input=move |ev| typed.set(event_target_value(&ev))
                />
                <button class="secondary" type="submit" disabled=move || typed.with(|t| t.trim().is_empty())>
                    "Add"
                </button>
            </form>
        }
        .into_any())
    };
    view! {
        <Section title="Connection" class="connection-card">
            <div class="kv">{rows}</div>
            {addresses}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </Section>
    }
}

/// The machine's round trips: the numbers, a verdict, and the recent ones as bars.
// screen: link-quality
#[component]
fn LinkQuality(machine: Memo<Option<Machine>>) -> impl IntoView {
    // The round trips seen while the page is open; the client keeps only the latest.
    let trips = RwSignal::new(Vec::<u32>::new());
    let last = Memo::new(move |_| {
        machine.with(|m| {
            m.as_ref().and_then(|m| {
                m.quality
                    .last_rtt_ms
                    .map(|ms| (ms, m.quality.average_rtt_ms))
            })
        })
    });
    Effect::new(move |_| {
        if let Some((ms, _)) = last.get() {
            trips.update(|trips| {
                trips.push(ms);
                if trips.len() > TRIPS {
                    trips.remove(0);
                }
            });
        }
    });
    let body = move || {
        let m = machine.get()?;
        let stats = machine::trip_stats(&m.quality)
            .into_iter()
            .map(|(label, value)| {
                view! {
                    <div class="stat">
                        <span class="stat-value">{value}</span>
                        <span class="caption secondary-text">{label}</span>
                    </div>
                }
            })
            .collect_view();
        let bars = trips.with(|trips| {
            (trips.len() > 1).then(|| {
                let top = trips.iter().copied().max().unwrap_or(1).max(50);
                trips
                    .iter()
                    .map(|ms| {
                        let height = (36 * ms / top).max(2);
                        view! {
                            <span
                                class=format!("trip {}", machine::trip_class(*ms))
                                style=format!("height: {height}px")
                                title=format!("{ms} ms")
                            ></span>
                        }
                    })
                    .collect_view()
            })
        });
        let verdict = match machine::verdict(&m.quality) {
            Some(verdict) => view! {
                <div class="verdict">
                    <span class=format!("reach {}", verdict.level.class()) aria-hidden="true"></span>
                    <div>
                        <p class="verdict-summary">{verdict.summary}</p>
                        {(!verdict.advice.is_empty()).then(|| view! { <p class="caption secondary-text">{verdict.advice}</p> })}
                    </div>
                </div>
            }
            .into_any(),
            None => view! { <p class="secondary-text">"Measuring…"</p> }.into_any(),
        };
        Some(
            view! {
                <div class="stats">{stats}</div>
                {bars.map(|bars| view! { <div class="trips">{bars}</div> })}
                {verdict}
            }
            .into_any(),
        )
    };
    view! {
        <Section title="Round trips" class="link-quality">
            {body}
        </Section>
    }
}

/// The machine's Turns at once: its limit, which owners change; what fits on the machine,
/// and how many turns run and wait now.
// screen: turn-limit
#[component]
fn TurnLimit(ctx: Ctx, machine: Memo<Option<Machine>>) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let saving = RwSignal::new(None::<u32>);
    let client = ctx.client.clone();
    let pick = Callback::new(move |value: u32| {
        let Some(host_id) = machine.with_untracked(|m| m.as_ref().map(|m| m.host_id.clone()))
        else {
            return;
        };
        saving.set(Some(value));
        error.set(None);
        let client = client.clone();
        spawn_local(async move {
            let sent = client
                .send(host_id, CommandBody::SetResourceLimits { max_turns: value })
                .await;
            // A later pick supersedes this one.
            if saving.get_untracked() == Some(value) {
                saving.set(None);
            }
            if let Err(err) = sent {
                error.set(Some(err.to_string()));
            }
        });
    });
    // What the row shows, without the load that changes every few seconds.
    let shown = Memo::new(move |_| {
        machine.with(|m| {
            m.as_ref().map(|m| {
                let owner = m.role == Some(Role::Owner);
                let turns = m.resources.as_ref().map(|r| {
                    (
                        r.max_turns,
                        machine::fit_hint(r.cpu_cores, r.memory_total_bytes),
                        format!("{} running · {} waiting", r.running_turns, r.waiting_turns),
                    )
                });
                (owner, turns)
            })
        })
    });
    let body = move || {
        let (owner, turns) = shown.get()?;
        let Some((max_turns, hint, now)) = turns else {
            return Some(view! { <p class="secondary-text">"Not reported yet"</p> }.into_any());
        };
        let value = saving.get().unwrap_or(max_turns);
        let control = if owner {
            view! {
                <input
                    class="turns"
                    type="number"
                    name="max-turns"
                    aria-label="Turns at once"
                    min="1"
                    max=MAX_TURNS_LIMIT.to_string()
                    prop:value=value.to_string()
                    on:change=move |ev| {
                        if let Ok(value) = event_target_value(&ev).trim().parse::<u32>() {
                            pick.run(value.clamp(1, MAX_TURNS_LIMIT));
                        }
                    }
                />
            }
            .into_any()
        } else {
            view! { <span class="stat-value">{value}</span> }.into_any()
        };
        Some(
            view! {
                <div class="kv-row">
                    <div class="kv-value">
                        <p>"Turns at once"</p>
                        <p class="caption secondary-text">{hint}</p>
                        <p class="caption secondary-text">{now}</p>
                    </div>
                    {control}
                </div>
                {move || saving.get().map(|_| view! { <p class="status">"Saving…"</p> })}
            }
            .into_any(),
        )
    };
    view! {
        <Section
            title="Capacity"
            caption="Agent turns this machine runs at the same time; more turns use more CPU and memory. The rest wait for a free slot."
            class="turn-limit"
        >
            {body}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </Section>
    }
}

/// Where devices reach the machine from outside its own networks: each removable, and one to
/// add. The machine advertises them in its hello, invites and claim links, and refuses one no
/// other device could reach.
// screen: public-addresses
#[component]
fn PublicAddresses(ctx: Ctx, host_id: HostId) -> impl IntoView {
    let asked = RwSignal::new(Asked::<Vec<String>>::Asking);
    let error = RwSignal::new(None::<String>);
    let typed = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let client = ctx.client.clone();
    // Reads the settings, and with `wanted` saves them with those addresses.
    let sync = Callback::new(move |wanted: Option<Vec<String>>| {
        let (client, host_id) = (client.clone(), host_id.clone());
        busy.set(true);
        spawn_local(async move {
            let result = async {
                let settings = match client.send(host_id.clone(), CommandBody::GetSettings).await {
                    Ok(CommandResult::Settings { settings, .. }) => settings,
                    Ok(_) => return Err("the machine did not send its settings".to_owned()),
                    Err(err) => return Err(err.to_string()),
                };
                let Some(wanted) = wanted else {
                    return Ok(settings.public_addresses);
                };
                let mut settings = *settings;
                settings.public_addresses = wanted;
                match client
                    .send(
                        host_id,
                        CommandBody::SetSettings {
                            settings: Box::new(settings),
                        },
                    )
                    .await
                {
                    Ok(CommandResult::Settings { settings, .. }) => Ok(settings.public_addresses),
                    Ok(_) => Err("the machine did not send its settings".to_owned()),
                    Err(err) => Err(err.to_string()),
                }
            }
            .await;
            busy.set(false);
            match result {
                Ok(addresses) => {
                    asked.set(Asked::Answered(addresses));
                    error.set(None);
                    typed.set(String::new());
                }
                // The page may have closed meanwhile.
                Err(err) if matches!(asked.try_get_untracked(), Some(Asked::Answered(_))) => {
                    error.set(Some(err))
                }
                Err(err) => asked.set(Asked::Failed(err)),
            }
        });
    });
    sync.run(None);
    let body = move || match asked.get() {
        Asked::Asking => {
            view! { <p class="secondary-text">"Reading its addresses…"</p> }.into_any()
        }
        Asked::Failed(why) => view! {
            <p class="error" role="alert">{format!("Couldn’t read its public addresses: {why}")}</p>
            <button class="secondary" on:click=move |_| sync.run(None)>"Try again"</button>
        }
        .into_any(),
        Asked::Answered(addresses) => {
            let none = addresses.is_empty().then(|| {
                view! { <p class="secondary-text">"None yet: reached only on its own networks, or through a hub"</p> }
            });
            let lines = addresses
                .iter()
                .map(|address| {
                    let kept: Vec<String> =
                        addresses.iter().filter(|a| *a != address).cloned().collect();
                    view! {
                        <li class="address-line" data-address=address.clone()>
                            <span class="mono address">{address.clone()}</span>
                            <span class="spacer"></span>
                            <button class="icon" title="Remove" aria-label=format!("Remove {address}")
                                disabled=move || busy.get()
                                on:click=move |_| sync.run(Some(kept.clone()))>"✕"</button>
                        </li>
                    }
                })
                .collect_view();
            let add = move || {
                let text = typed.get_untracked().trim().to_owned();
                if text.is_empty() {
                    return;
                }
                let mut wanted = addresses.clone();
                wanted.push(text);
                sync.run(Some(wanted));
            };
            view! {
                {none}
                <ul class="addresses public">{lines}</ul>
                <form class="inline-add" on:submit=move |ev| { ev.prevent_default(); add(); }>
                    <input
                        class="mono"
                        name="public-address"
                        placeholder="host:port or https://host"
                        aria-label="Add a public address"
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || typed.get()
                        on:input=move |ev| typed.set(event_target_value(&ev))
                    />
                    <button
                        class="secondary"
                        type="submit"
                        data-action="add-public-address"
                        disabled=move || busy.get() || typed.with(|t| t.trim().is_empty())
                    >
                        "Add"
                    </button>
                </form>
            }
            .into_any()
        }
    };
    view! {
        <Section
            title="Public addresses"
            caption="A port forward or TCP proxy to port 7447, or a VPN address, as host:port; or a tunnel that unwraps HTTPS, such as a Cloudflare Tunnel, as its https:// URL. A browser reaches it only through a tunnel."
            class="public-addresses"
        >
            {body}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </Section>
    }
}

/// The machine's Hub work: the most the scheduled jobs and agents' work its hub sends it may
/// do there. Whether the hub sends it any is its 24/7 mark, kept as it is here.
// screen: machine-hub-work
#[component]
fn HubWork(ctx: Ctx, host_id: HostId) -> impl IntoView {
    let asked = RwSignal::new(Asked::<HubWorkSettings>::Asking);
    let error = RwSignal::new(None::<String>);
    let client = ctx.client.clone();
    let send = Callback::new(move |command: CommandBody| {
        let (client, host_id) = (client.clone(), host_id.clone());
        spawn_local(async move {
            match client.send(host_id, command).await {
                Ok(CommandResult::HubWork { settings }) => {
                    asked.set(Asked::Answered(settings));
                    error.set(None);
                }
                Ok(_) => error.set(Some("the machine did not send its hub work".to_owned())),
                // The page may have closed meanwhile.
                Err(err) if matches!(asked.try_get_untracked(), Some(Asked::Answered(_))) => {
                    error.set(Some(err.to_string()))
                }
                Err(err) => asked.set(Asked::Failed(err.to_string())),
            }
        });
    });
    send.run(CommandBody::GetHubWork);
    let body = move || {
        match asked.get() {
        Asked::Asking => view! { <p class="secondary-text">"Reading its hub work…"</p> }.into_any(),
        Asked::Failed(why) => {
            view! { <p class="error" role="alert">{format!("Couldn’t read the hub work: {why}")}</p> }
                .into_any()
        }
        Asked::Answered(settings) => {
            let options = MODES
                .iter()
                .map(|mode| {
                    view! {
                        <option value=machine::mode_key(*mode) selected=*mode == settings.max_permission>
                            {machine::mode_label(*mode)}
                        </option>
                    }
                })
                .collect_view();
            view! {
                <label class="kv-row" for="hub-work-mode">
                    <span class="kv-value">
                        <span>"Highest permission for hub work"</span>
                        <span class="caption secondary-text">" · Hub work never runs with more"</span>
                    </span>
                    <select
                        id="hub-work-mode"
                        on:change=move |ev| {
                            let key = event_target_value(&ev);
                            if let Some(mode) = MODES.iter().find(|m| machine::mode_key(**m) == key) {
                                send.run(CommandBody::SetHubWork {
                                    settings: HubWorkSettings { max_permission: *mode, ..settings },
                                });
                            }
                        }
                    >
                        {options}
                    </select>
                </label>
            }
            .into_any()
        }
    }
    };
    view! {
        <Section
            title="Hub work"
            caption="Scheduled jobs and agents’ work your hub sends to this machine."
            class="hub-work"
        >
            {body}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </Section>
    }
}
