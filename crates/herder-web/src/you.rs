//! You: your passkeys, your devices, approving your other devices, and how to get back in,
//! as the Mac's You page. A passkey opens its sheet; Add a passkey adds one to every machine
//! you are on; Add a device shows the link a new device signs in with.

use herder_client_core::ConnectionState;
use herder_protocol::{HostId, PasskeyKey, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::fleet_people::{self, FleetPeople};
use crate::people::{self, Column, Device, Kind, You};
use crate::people_view::{ConfirmBox, Confirming, run};
use crate::sheet::{Avatar, Callout, CopyButton, QrCode, SectionHead, Sheet, Working};

/// What the You page shows over itself.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Over {
    /// A passkey, by its credential id.
    Passkey(String),
    AddPasskey,
    AddDevice,
}

/// You, as the machines list you now, once one has.
fn you(ctx: &Ctx, fp: FleetPeople) -> Memo<Option<You>> {
    let machines = ctx.machines;
    Memo::new(move |_| {
        let machines = machines.get();
        let directory = fp.directory(&machines)?;
        Some(fp.people.with(|people| You::new(&directory, people)))
    })
}

/// The You page: you, your passkeys, your devices with a switch per machine, approving other
/// devices, and Recovery. With `devices_only`, the Hub area's Devices: your devices alone.
// screen: you
#[component]
pub fn YouPage(
    ctx: Ctx,
    recovery: Callback<()>,
    approve: Callback<()>,
    #[prop(optional)] devices_only: bool,
) -> impl IntoView {
    let fp = FleetPeople::follow(&ctx);
    let you = you(&ctx, fp);
    let over = RwSignal::new(None::<Over>);
    let error = RwSignal::new(None::<String>);
    let confirming = RwSignal::new(None::<Confirming>);

    let page_ctx = ctx.clone();
    let page = move || {
        let Some(you) = you.get() else {
            let failures = fp.failures.get();
            if failures.is_empty() {
                return view! { <Working doing="Asking your machines…" /> }.into_any();
            }
            let ctx = page_ctx.clone();
            let why: Vec<String> = failures.into_values().collect();
            return view! {
                <Callout
                    tone="warning"
                    title=if devices_only { "Couldn't load your devices" } else { "Couldn't load your passkeys" }
                    message=why.join("\n")
                >
                    <button class="secondary" on:click=move |_| fp.reload(&ctx)>"Try again"</button>
                </Callout>
            }
            .into_any();
        };
        let ctx = page_ctx.clone();
        let now = Timestamp::now();
        let passkeys = you
            .passkeys
            .iter()
            .map(|passkey| {
                let id = passkey.id().to_owned();
                view! {
                    <li class="group-row">
                        <button
                            class="row-main"
                            data-passkey=id.clone()
                            on:click=move |_| over.set(Some(Over::Passkey(id.clone())))
                        >
                            <span class="row-mark" aria-hidden="true">"⚿"</span>
                            <span class="row-text">
                                <span class="row-title">{passkey.title()}</span>
                                <span class="row-subtitle">{you.summary(passkey)}</span>
                            </span>
                            <span class="chevron" aria-hidden="true">"›"</span>
                        </button>
                    </li>
                }
            })
            .collect_view();
        let devices = you
            .devices
            .iter()
            .map(|device| {
                let ctx = ctx.clone();
                let summary = you.device_summary(device, now);
                let sign_out = (!device.current).then(|| {
                    let (ctx, device) = (ctx.clone(), device.clone());
                    view! {
                        <button
                            class="danger-text small"
                            on:click=move |_| {
                                let (ctx, device) = (ctx.clone(), device.clone());
                                confirming.set(Some(Confirming {
                                    title: format!("Sign out {}?", device.title()),
                                    detail: "Every machine you are on forgets it. It can sign in \
                                             again with your passkey."
                                        .to_owned(),
                                    verb: "Sign out".to_owned(),
                                    run: Callback::new(move |()| {
                                        let (task, device) = (ctx.clone(), device.clone());
                                        run(&ctx, fp, error, async move {
                                            fleet_people::sign_out(&task, &device, None).await
                                        });
                                    }),
                                }));
                            }
                        >
                            "Sign out…"
                        </button>
                    }
                });
                let switches = (device.kind != Kind::Terminal).then(|| {
                    you.columns
                        .iter()
                        .map(|column| {
                            view! {
                                <MachineSwitch
                                    ctx=ctx.clone()
                                    fp=fp
                                    device=device.clone()
                                    column=column.clone()
                                    error=error
                                    confirming=confirming
                                />
                            }
                        })
                        .collect_view()
                });
                view! {
                    <li class="group-row" data-device=device.id.clone()>
                        <span class="row-mark" aria-hidden="true">{device.glyph()}</span>
                        <span class="row-text">
                            <span class="row-title">{device.title()}</span>
                            <span class="row-subtitle">{summary}</span>
                        </span>
                        {sign_out}
                    </li>
                    {switches}
                }
            })
            .collect_view();
        let cover = if you.covered() {
            format!("Covered: {}", you.coverage().trim_end_matches('.'))
        } else {
            "Add a second passkey so losing one never locks you out".to_owned()
        };
        let devices = view! {
            <section>
                <SectionHead title="Devices" count=you.devices.len() />
                <ul class="group">
                    {devices}
                    <li class="group-row add">
                        <button
                            class="row-main"
                            data-action="add-device"
                            on:click=move |_| over.set(Some(Over::AddDevice))
                        >
                            <span class="row-icon" aria-hidden="true">"+"</span>
                            <span class="row-title">"Add a device…"</span>
                        </button>
                    </li>
                </ul>
                <p class="footnote">
                    "Turn a machine off to sign that device out of it, and on to let it back in. \
                     A new machine of yours is on for every device."
                </p>
            </section>
        };
        if devices_only {
            return view! {
                {move || {
                    error.get().map(|why| view! { <Callout tone="danger" title="Couldn't change that" message=why /> })
                }}
                <ConfirmBox confirming=confirming />
                {devices}
            }
            .into_any();
        }
        view! {
            <header class="you-header">
                <Avatar name=you.person.name.clone() />
                <div>
                    <h2>{you.person.name.clone()}</h2>
                    <p class="secondary-text">{you.roles()}</p>
                </div>
            </header>
            {move || {
                error.get().map(|why| view! { <Callout tone="danger" title="Couldn't change that" message=why /> })
            }}
            <ConfirmBox confirming=confirming />
            <section>
                <SectionHead title="Passkeys" count=you.passkeys.len() />
                <ul class="group">
                    {passkeys}
                    <li class="group-row add">
                        <button
                            class="row-main"
                            data-action="add-passkey"
                            on:click=move |_| over.set(Some(Over::AddPasskey))
                        >
                            <span class="row-icon" aria-hidden="true">"+"</span>
                            <span class="row-title">"Add a passkey…"</span>
                        </button>
                    </li>
                </ul>
            </section>
            {devices}
            <section>
                <SectionHead title="Other devices and browsers" />
                <ul class="group">
                    <li class="group-row add">
                        <button
                            class="row-main"
                            data-action="approve"
                            on:click=move |_| approve.run(())
                        >
                            <span class="row-icon" aria-hidden="true">"✓"</span>
                            <span class="row-text">
                                <span class="row-title">"Approve a sign-in…"</span>
                                <span class="row-subtitle">
                                    "A terminal's or browser's code, or a herder link"
                                </span>
                            </span>
                        </button>
                    </li>
                </ul>
            </section>
            <section>
                <SectionHead title="Recovery" />
                <ul class="group">
                    <li class="group-row">
                        <button class="row-main" data-action="recovery" on:click=move |_| recovery.run(())>
                            <span class="row-text">
                                <span class="row-title">"If you lose your devices"</span>
                                <span class="row-subtitle">{cover}</span>
                            </span>
                            <span class="chevron" aria-hidden="true">"›"</span>
                        </button>
                    </li>
                </ul>
            </section>
        }
        .into_any()
    };

    let sheet_ctx = ctx.clone();
    let close = Callback::new(move |()| over.set(None));
    let sheet = move || {
        let ctx = sheet_ctx.clone();
        match over.get()? {
            Over::Passkey(id) => {
                Some(view! { <PasskeySheet ctx=ctx fp=fp you=you id=id close=close /> }.into_any())
            }
            Over::AddPasskey => {
                let you = you.get_untracked()?;
                Some(view! { <AddPasskeySheet ctx=ctx fp=fp you=you close=close /> }.into_any())
            }
            Over::AddDevice => Some(view! { <AddDeviceSheet ctx=ctx close=close /> }.into_any()),
        }
    };
    view! {
        <div class="you-page">{page}</div>
        {sheet}
    }
}

/// A machine's switch under a device of yours: on while it is signed in there. Off signs it out
/// there; on lets it back in with your passkey, for a device your hub knows.
#[component]
fn MachineSwitch(
    ctx: Ctx,
    fp: FleetPeople,
    device: Device,
    column: Column,
    error: RwSignal<Option<String>>,
    confirming: RwSignal<Option<Confirming>>,
) -> impl IntoView {
    let on = device.paired.contains_key(&column.id);
    let disabled = !on && device.card.is_none();
    let name = column.name.clone();
    let toggle = move |ev: leptos::ev::Event| {
        let wanted = event_target_checked(&ev);
        let (ctx, device, host) = (ctx.clone(), device.clone(), column.id.clone());
        if wanted {
            let task = ctx.clone();
            run(&ctx, fp, error, async move {
                fleet_people::trust(&task, &device, &host).await?;
                // This browser forgot the machine when it was turned off.
                if device.current {
                    task.client
                        .unforget(host)
                        .map_err(crate::sign_in::describe)?;
                }
                Ok(())
            });
            return;
        }
        // Back on until the person confirms.
        if let Some(input) = ev
            .target()
            .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlInputElement>(t).ok())
        {
            input.set_checked(true);
        }
        let name = column.name.clone();
        let detail = if device.current {
            format!(
                "This browser stops using {name} and forgets it. Turn the machine on again here."
            )
        } else {
            format!("It can't use {name} after that; its sessions there stop updating on it.")
        };
        confirming.set(Some(Confirming {
            title: format!("Sign out {} of {name}?", device.title()),
            detail,
            verb: "Sign out".to_owned(),
            run: Callback::new(move |()| {
                let (task, device, host) = (ctx.clone(), device.clone(), host.clone());
                run(&ctx, fp, error, async move {
                    let signed_out = fleet_people::sign_out(&task, &device, Some(&host)).await;
                    if device.current {
                        // The machine closes this browser's connection as it signs it out,
                        // which can cut its answer off: forgetting it here is what counts.
                        return task.client.forget(host).map_err(crate::sign_in::describe);
                    }
                    signed_out
                });
            }),
        }));
    };
    view! {
        <li class="group-row switch-row">
            <label class="switch">
                <span class="row-title">{name}</span>
                <input type="checkbox" role="switch" checked=on disabled=disabled on:change=toggle />
            </label>
        </li>
    }
}

/// One passkey: where it is kept, when it was added, the machines that know it and its
/// credential id, with Remove, which says what still works afterwards. The last passkey has
/// no Remove.
// screen: passkey
#[component]
fn PasskeySheet(
    ctx: Ctx,
    fp: FleetPeople,
    you: Memo<Option<You>>,
    id: String,
    close: Callback<()>,
) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let removing = RwSignal::new(false);
    let confirming = RwSignal::new(None::<Confirming>);
    let key = id.clone();
    let found = Memo::new(move |_| {
        let you = you.get()?;
        let passkey = you.passkeys.iter().find(|p| p.id() == key)?.clone();
        Some((you, passkey))
    });
    let title = Signal::derive(move || {
        found
            .with(|f| f.as_ref().and_then(|(_, p)| p.store()))
            .map_or_else(|| "Passkey".to_owned(), |store| format!("{store} passkey"))
    });
    let body = move || {
        let (you, passkey) = found.get()?;
        let added = passkey.key.added_at.map_or_else(
            || "—".to_owned(),
            |at| format!("{}, {}", people::day(at), &at.to_string()[..4]),
        );
        let machines = passkey
            .machines
            .iter()
            .map(|c| view! { <li class="group-row"><span class="row-title">{c.name.clone()}</span></li> })
            .collect_view();
        let last = you.passkeys.len() == 1;
        let ctx = ctx.clone();
        let remove = {
            let after = you.after_removing(&passkey);
            let passkey = passkey.clone();
            move |_| {
                let (ctx, passkey) = (ctx.clone(), passkey.clone());
                confirming.set(Some(Confirming {
                    title: format!("Remove this {} passkey?", passkey.title()),
                    detail: after.clone(),
                    verb: "Remove".to_owned(),
                    run: Callback::new(move |()| {
                        let (ctx, passkey) = (ctx.clone(), passkey.clone());
                        removing.set(true);
                        error.set(None);
                        spawn_local(async move {
                            let removed = fleet_people::remove_passkey(&ctx, &passkey).await;
                            removing.try_set(false);
                            fp.reload(&ctx);
                            match removed {
                                Ok(()) => close.run(()),
                                Err(err) => {
                                    error.try_set(Some(err));
                                }
                            }
                        });
                    }),
                }));
            }
        };
        Some(view! {
            <dl class="facts">
                <dt>"Added"</dt>
                <dd>{added}</dd>
                <dt>"Credential"</dt>
                <dd class="mono">{passkey.id().to_owned()}</dd>
            </dl>
            <SectionHead title="Known by" count=passkey.machines.len() />
            <ul class="group">{machines}</ul>
            {last.then(|| view! { <p class="footnote">{you.after_removing(&passkey)}</p> })}
            {move || {
                error.get().map(|why| view! { <Callout tone="danger" title="Couldn't remove it everywhere" message=why /> })
            }}
            <ConfirmBox confirming=confirming />
            {(!last)
                .then(|| {
                    view! {
                        <div class="sheet-foot">
                            <button class="danger-text" data-action="remove-passkey" on:click=remove>
                                {move || if removing.get() { "Removing…" } else { "Remove passkey…" }}
                            </button>
                        </div>
                    }
                })}
        })
    };
    view! {
        <Sheet title=title subtitle=people::short(&id) close=close kind="passkey">
            {body}
        </Sheet>
    }
}

/// How adding the new passkey went on one machine.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    Waiting,
    Adding,
    Added,
    Failed(String),
}

impl Progress {
    fn pending(&self) -> bool {
        matches!(self, Self::Waiting | Self::Failed(_))
    }
}

/// Add a passkey: then adding it to every machine you are on, one after the other, live. The
/// first makes it, approved by your passkey; every other learns it from the first's listing.
// screen: add-passkey
#[component]
fn AddPasskeySheet(ctx: Ctx, fp: FleetPeople, you: You, close: Callback<()>) -> impl IntoView {
    let connected: Vec<HostId> = ctx.machines.with_untracked(|ms| {
        ms.iter()
            .filter(|m| m.connection == ConnectionState::Connected)
            .map(|m| m.host_id.clone())
            .collect()
    });
    // The connected machines first, so the passkey is made on one that answers.
    let mut columns = you.columns.clone();
    columns.sort_by_key(|c| !connected.contains(&c.id));
    let rows: RwSignal<Vec<(Column, Progress)>> = RwSignal::new(
        columns
            .into_iter()
            .map(|c| (c, Progress::Waiting))
            .collect(),
    );
    let key = RwSignal::new(None::<PasskeyKey>);
    let running = RwSignal::new(false);
    let started = RwSignal::new(false);
    let (me, name) = (you.person.id.clone(), you.person.name.clone());
    let start = move |_| {
        if running.get_untracked() {
            return;
        }
        running.set(true);
        started.set(true);
        let (ctx, me, name) = (ctx.clone(), me.clone(), name.clone());
        spawn_local(async move {
            let count = rows.with_untracked(Vec::len);
            for at in 0..count {
                let Some((column, state)) = rows.with_untracked(|r| r.get(at).cloned()) else {
                    break;
                };
                if !state.pending() {
                    continue;
                }
                rows.try_update(|r| r[at].1 = Progress::Adding);
                let made = match key.get_untracked() {
                    Some(made) => fleet_people::spread_passkey(&ctx, &column.id, &me, &made).await,
                    None => match fleet_people::make_passkey(&ctx, &column.id, &me, &name).await {
                        Ok(made) => {
                            key.try_set(Some(made));
                            Ok(())
                        }
                        Err(err) => {
                            // Trying the next machine would make yet another passkey.
                            rows.try_update(|r| r[at].1 = Progress::Failed(err));
                            break;
                        }
                    },
                };
                rows.try_update(|r| {
                    r[at].1 = match made {
                        Ok(()) => Progress::Added,
                        Err(err) => Progress::Failed(err),
                    }
                });
            }
            running.try_set(false);
            fp.reload(&ctx);
        });
    };
    let start_again = start.clone();
    let summary = move || {
        let total = rows.with(Vec::len);
        let added = rows.with(|r| r.iter().filter(|(_, s)| *s == Progress::Added).count());
        let pending = rows.with(|r| r.iter().filter(|(_, s)| s.pending()).count());
        if !started.get() {
            format!(
                "herder adds it to your {}. Your browser asks for each one; keep it in another \
                 password manager or on a security key, not the one this browser uses.",
                people::machines(total)
            )
        } else if running.get() {
            format!("Added to {added} of {total} so far.")
        } else if pending == 0 {
            format!("Added to all {total}.")
        } else {
            format!("Added to {added} of {total}. Try again once the rest can be reached.")
        }
    };
    let list = move || {
        started.get().then(|| {
            let rows = rows
                .get()
                .into_iter()
                .map(|(column, state)| {
                    let (class, line) = match &state {
                        Progress::Waiting => ("waiting", "Waiting".to_owned()),
                        Progress::Adding => ("adding", "Adding…".to_owned()),
                        Progress::Added => ("added", "Added".to_owned()),
                        Progress::Failed(why) => ("failed", why.clone()),
                    };
                    view! {
                        <li class="group-row" data-adding=class>
                            <span class=format!("adding-glyph {class}") aria-hidden="true"></span>
                            <span class="row-text">
                                <span class="row-title">{column.name}</span>
                                <span class="row-subtitle">{line}</span>
                            </span>
                        </li>
                    }
                })
                .collect_view();
            view! { <ul class="group">{rows}</ul> }
        })
    };
    let foot = move || {
        let pending = rows.with(|r| r.iter().any(|(_, s)| s.pending()));
        let start = start_again.clone();
        if !started.get() {
            view! {
                <button class="primary" data-action="create-passkey" on:click=start>
                    "Create passkey"
                </button>
            }
            .into_any()
        } else if pending && !running.get() {
            view! {
                <button class="secondary" on:click=move |_| close.run(())>"Done"</button>
                <button class="primary" on:click=start>"Try again"</button>
            }
            .into_any()
        } else {
            view! {
                <button class="primary" disabled=move || running.get() on:click=move |_| close.run(())>
                    "Done"
                </button>
            }
            .into_any()
        }
    };
    view! {
        <Sheet
            title="Add a passkey"
            subtitle="Keep a second passkey, so losing one never locks you out."
            close=close
            kind="add-passkey"
        >
            <p class="footnote">{summary}</p>
            {list}
            <div class="sheet-foot">{foot}</div>
        </Sheet>
    }
}

/// If you lose your devices: how to get back in, written down before it is needed, and whether
/// you are covered.
// screen: recovery
#[component]
pub fn RecoveryPage(ctx: Ctx) -> impl IntoView {
    let fp = FleetPeople::follow(&ctx);
    let you = you(&ctx, fp);
    let adding = RwSignal::new(false);
    let cover = move || {
        let you = you.get()?;
        Some(if you.covered() {
            view! { <Callout tone="success" title="You're covered" message=you.coverage() /> }
                .into_any()
        } else {
            view! {
                <Callout
                    tone="warning"
                    title="Add a second passkey"
                    message="With one passkey, losing it locks you out of every machine."
                >
                    <button class="primary" on:click=move |_| adding.set(true)>
                        "Add a passkey…"
                    </button>
                </Callout>
            }
            .into_any()
        })
    };
    let sheet = move || {
        if !adding.get() {
            return None;
        }
        let you = you.get_untracked()?;
        Some(view! {
            <AddPasskeySheet
                ctx=ctx.clone()
                fp=fp
                you=you
                close=Callback::new(move |()| adding.set(false))
            />
        })
    };
    let case = |glyph: &'static str, title: &'static str, detail: &'static str| {
        view! {
            <li class="group-row case">
                <span class="row-mark" aria-hidden="true">{glyph}</span>
                <span class="row-text">
                    <span class="row-title">{title}</span>
                    <span class="row-subtitle">{detail}</span>
                </span>
            </li>
        }
    };
    view! {
        <div class="recovery-page">
            {cover}
            <ul class="group">
                {case(
                    "▯",
                    "Lost one device",
                    "Sign it out from any other: You › Devices. It can't use your machines after that.",
                )}
                {case(
                    "⚿",
                    "Lost every device",
                    "Your passkey is synced. On a new device, open herder.sh/app, paste a \
                     machine's address or a herder link, and sign in with your passkey.",
                )}
                {case(
                    "›_",
                    "Lost your passkeys too",
                    "Anyone with a shell on a machine can run herder claim to become its owner. \
                     Do it on each, then remove the old you.",
                )}
            </ul>
        </div>
        {sheet}
    }
}

/// Add › A device of yours: the `herder://fleet` link of every machine this browser has, as a
/// QR code to scan or a link to copy, which a new device signs in with using your passkey.
/// Nearby discovery is Apple's; a browser shares the link.
// screen: add-device
#[component]
fn AddDeviceSheet(ctx: Ctx, close: Callback<()>) -> impl IntoView {
    let link = RwSignal::new(None::<Result<(String, usize), String>>);
    spawn_local(async move {
        let shared = ctx
            .client
            .share()
            .await
            .map(|link| (link.to_string(), link.machines.len()))
            .map_err(crate::sign_in::describe);
        link.try_set(Some(shared));
    });
    let body = move || match link.get() {
        None => view! { <Working doing="Making the link…" /> }.into_any(),
        Some(Err(why)) => {
            view! { <Callout tone="danger" title="Couldn't make the link" message=why /> }
                .into_any()
        }
        Some(Ok((text, machines))) => {
            let yours = if machines == 1 {
                "your machine's name and address".to_owned()
            } else {
                format!("the names and addresses of your {machines} machines")
            };
            view! {
                <QrCode text=text.clone() label="QR code of the link" />
                <p class="footnote">
                    {format!(
                        "Scan it with the new device's camera, or copy the link and paste it in \
                         herder there. It holds {yours}, not keys: each machine still asks the new \
                         device for your passkey."
                    )}
                </p>
                <textarea class="mono link" readonly rows="3" data-link="fleet" prop:value=text.clone()></textarea>
                <div class="sheet-foot">
                    <CopyButton text=text action="copy-fleet" />
                    <button class="primary" on:click=move |_| close.run(())>"Done"</button>
                </div>
            }
            .into_any()
        }
    };
    view! {
        <Sheet
            title="Add a device"
            subtitle="On the new device, open herder or herder.sh/app and paste this link, or scan the code."
            close=close
            kind="add-device"
        >
            {body}
        </Sheet>
    }
}
