//! People: everyone on your machines, or on one, each with their role as a menu; a person's
//! sheet with their role per machine, their devices and Remove; and Invite, which makes one
//! link a teammate joins every ticked machine with, as the Mac's.

use std::collections::BTreeSet;
use std::future::Future;

use herder_client_core::ConnectionState;
use herder_protocol::{HostId, PersonId, Role, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::fleet_people::{self, FleetPeople};
use crate::people::{self, Device, Directory, FleetRole, Person};
use crate::sheet::{Avatar, Callout, CopyButton, QrCode, SectionHead, Sheet, Working};

/// What the people pages say a role is.
pub const LEGEND: &str = "Owners can do everything, terminals included. Members drive sessions and never get a terminal.";

/// A destructive change, asked before it is made: what it does and what still works.
#[derive(Clone)]
pub struct Confirming {
    pub title: String,
    pub detail: String,
    pub verb: String,
    pub run: Callback<()>,
}

/// The question a [`Confirming`] asks, in place, with Cancel and its verb.
#[component]
pub fn ConfirmBox(confirming: RwSignal<Option<Confirming>>) -> impl IntoView {
    move || {
        confirming.get().map(|c| {
            let run = c.run;
            let label = c.title.clone();
            view! {
                <div class="confirm-box" role="alertdialog" aria-label=label>
                    <strong>{c.title}</strong>
                    <p class="secondary-text">{c.detail}</p>
                    <div class="actions end">
                        <button class="secondary" on:click=move |_| confirming.set(None)>
                            "Cancel"
                        </button>
                        <button
                            class="danger"
                            data-action="confirm"
                            on:click=move |_| {
                                confirming.set(None);
                                run.run(());
                            }
                        >
                            {c.verb}
                        </button>
                    </div>
                </div>
            }
        })
    }
}

/// Runs `action`, then asks the machines again; `error` gets why it failed.
pub fn run(
    ctx: &Ctx,
    fp: FleetPeople,
    error: RwSignal<Option<String>>,
    action: impl Future<Output = Result<(), String>> + 'static,
) {
    error.set(None);
    let ctx = ctx.clone();
    spawn_local(async move {
        if let Err(err) = action.await {
            error.try_set(Some(err));
        }
        fp.reload(&ctx);
    });
}

/// Gives `person` `role` on `host`, or on every machine of `directory` for none: a member on
/// every one but the hubs, where a member has nothing to do. No role takes their access away.
fn set_role(
    ctx: &Ctx,
    fp: FleetPeople,
    error: RwSignal<Option<String>>,
    directory: &Directory,
    person: Person,
    role: Option<Role>,
    host: Option<HostId>,
) {
    let hosts: Vec<_> = match host {
        Some(host) => directory
            .columns
            .iter()
            .filter(|c| c.id == host)
            .cloned()
            .collect(),
        None => directory.columns_for(role),
    };
    let people = fp.people.get_untracked();
    let task_ctx = ctx.clone();
    run(ctx, fp, error, async move {
        fleet_people::set_role(&task_ctx, &people, &person, role, &hosts).await
    });
}

/// People on every machine, or on `only`: the People section, then each person's sheet and
/// Invite over it. You open You.
// screen: people-page
#[component]
pub fn PeoplePage(ctx: Ctx, only: Option<HostId>, open_you: Callback<()>) -> impl IntoView {
    let fp = FleetPeople::follow(&ctx);
    let machines = ctx.machines;
    let scope = only.clone();
    let directory = Memo::new(move |_| {
        let machines = machines.get();
        fp.directory(&machines)
            .map(|d| match &scope {
                Some(host) => d.only(host),
                None => d,
            })
            .filter(|d| !d.columns.is_empty())
    });
    let shown: RwSignal<Option<PersonId>> = RwSignal::new(None);
    let inviting = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let state_ctx = ctx.clone();
    let state_only = only.clone();
    let state = move || {
        if directory.with(Option::is_some) {
            return None;
        }
        let failed = fp.failures.with(|f| match &state_only {
            Some(host) => f.get(host).cloned(),
            None => f.values().next().cloned(),
        });
        let machine = state_only
            .as_ref()
            .and_then(|host| machines.with(|ms| ms.iter().find(|m| &m.host_id == host).cloned()));
        let ctx = state_ctx.clone();
        Some(match (failed, machine) {
            (Some(why), _) => view! {
                <Callout tone="warning" title="Couldn't list the people" message=why>
                    <button class="secondary" on:click=move |_| fp.reload(&ctx)>
                        "Try again"
                    </button>
                </Callout>
            }
            .into_any(),
            (None, Some(m)) if m.connection != ConnectionState::Connected => view! {
                <p class="empty">
                    {format!("{} is offline. Its people show here once it connects.", m.name)}
                </p>
            }
            .into_any(),
            _ => view! { <Working doing="Asking your machines…" /> }.into_any(),
        })
    };

    let section_ctx = ctx.clone();
    let section = move || {
        let directory = directory.get()?;
        let ctx = section_ctx.clone();
        let roles = directory.clone();
        let set = Callback::new(move |(person, role): (Person, Option<Role>)| {
            set_role(&ctx, fp, error, &roles, person, role, None);
        });
        Some(view! {
            <PeopleSection
                directory=directory
                set_role=set
                show=Callback::new(move |person: Person| shown.set(Some(person.id)))
                open_you=open_you
                invite=Callback::new(move |()| inviting.set(true))
            />
        })
    };

    let sheet_ctx = ctx.clone();
    let person_sheet = move || {
        let id = shown.get()?;
        Some(view! {
            <PersonSheet
                ctx=sheet_ctx.clone()
                fp=fp
                directory=directory
                person=id
                close=Callback::new(move |()| shown.set(None))
            />
        })
    };
    let invite_ctx = ctx.clone();
    let invite_sheet = move || {
        inviting.get().then(|| {
            view! {
                <InviteSheet
                    ctx=invite_ctx.clone()
                    only=only.clone()
                    close=Callback::new(move |()| inviting.set(false))
                />
            }
        })
    };
    view! {
        <div class="people-page">
            {move || {
                error
                    .get()
                    .map(|why| {
                        view! {
                            <Callout tone="danger" title="That change didn't go through" message=why />
                        }
                    })
            }}
            {state}
            {section}
        </div>
        {person_sheet}
        {invite_sheet}
    }
}

/// The People section: one row per person, you first, each with their role across the machines
/// as a menu. A row opens the person's sheet, or You for you.
// screen: people
#[component]
pub fn PeopleSection(
    directory: Directory,
    set_role: Callback<(Person, Option<Role>)>,
    show: Callback<Person>,
    open_you: Callback<()>,
    invite: Callback<()>,
) -> impl IntoView {
    let everyone = directory.everyone();
    let count = everyone.len();
    let rows = everyone
        .into_iter()
        .map(|person| {
            let mine = person.id == directory.me.id;
            let role = directory.fleet_role(&person);
            let subtitle = directory.subtitle(&person);
            let shown = person.clone();
            let open = move |_| {
                if mine {
                    open_you.run(());
                } else {
                    show.run(shown.clone());
                }
            };
            let accessory = if mine {
                view! {
                    <span class="pill">"You"</span>
                    <span class="secondary-text">{role.title()}</span>
                }
                .into_any()
            } else {
                let menu = person.clone();
                let chosen = person.clone();
                view! {
                    <select
                        class="value-menu"
                        aria-label=format!("Role of {}", menu.name)
                        data-role-of=menu.id.to_string()
                        on:change=move |ev| match event_target_value(&ev).as_str() {
                            "owner" => set_role.run((chosen.clone(), Some(Role::Owner))),
                            "member" => set_role.run((chosen.clone(), Some(Role::Member))),
                            _ => show.run(chosen.clone()),
                        }
                    >
                        <option value="owner" selected=role == FleetRole::Owner>"Owner on all"</option>
                        <option value="member" selected=role == FleetRole::Member>"Member on all"</option>
                        <option value="custom" selected=role == FleetRole::Custom>"Per machine…"</option>
                    </select>
                }
                .into_any()
            };
            view! {
                <li class="group-row" data-person=person.id.to_string()>
                    <button class="row-main" on:click=open>
                        <Avatar name=person.name.clone() />
                        <span class="row-text">
                            <span class="row-title">{person.name.clone()}</span>
                            <span class="row-subtitle">{subtitle}</span>
                        </span>
                    </button>
                    <span class="row-accessory">{accessory}</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <section class="people">
            <div class="section-line">
                <SectionHead title="People" count=count />
                <span class="info" title=LEGEND aria-label=LEGEND>"ⓘ"</span>
            </div>
            <ul class="group">
                {rows}
                <li class="group-row add">
                    <button class="row-main" data-action="invite" on:click=move |_| invite.run(())>
                        <span class="row-icon" aria-hidden="true">"+"</span>
                        <span class="row-title">"Invite a teammate…"</span>
                    </button>
                </li>
            </ul>
            <p class="footnote">{LEGEND}</p>
        </section>
    }
}

/// A teammate's sheet: their role on all your machines or on each one, their devices, each
/// signed out on its own, This is me, and Remove, which takes them off every machine the
/// sheet covers. It follows each change, and closes once they are gone.
// screen: person
#[component]
pub fn PersonSheet(
    ctx: Ctx,
    fp: FleetPeople,
    directory: Memo<Option<Directory>>,
    person: PersonId,
    close: Callback<()>,
) -> impl IntoView {
    let error = RwSignal::new(None::<String>);
    let confirming = RwSignal::new(None::<Confirming>);
    let per_machine = RwSignal::new(false);
    let id = person.clone();
    let found = Memo::new(move |_| {
        let directory = directory.get()?;
        let person = directory.teammates.iter().find(|p| p.id == id)?.clone();
        Some((directory, person))
    });
    let title = Signal::derive(move || {
        found
            .with(|f| f.as_ref().map(|(_, p)| p.name.clone()))
            .unwrap_or_default()
    });
    let body = move || {
        let (directory, person) = found.get()?;
        let ctx = ctx.clone();
        let role = directory.fleet_role(&person);
        let shown_role = if per_machine.get() {
            FleetRole::Custom
        } else {
            role
        };
        let place = match &directory.columns[..] {
            [one] => one.name.clone(),
            _ => "all your machines".to_owned(),
        };
        let set = {
            let (ctx, directory, person) = (ctx.clone(), directory.clone(), person.clone());
            move |role: Option<Role>, host: Option<HostId>| {
                set_role(&ctx, fp, error, &directory, person.clone(), role, host);
            }
        };
        let segment = {
            let set = set.clone();
            move |value: FleetRole, label: &'static str| {
                let set = set.clone();
                view! {
                    <button
                        class="segment"
                        aria-pressed=(shown_role == value).to_string()
                        data-role=label
                        on:click=move |_| {
                            per_machine.set(value == FleetRole::Custom);
                            match value {
                                FleetRole::Owner => set(Some(Role::Owner), None),
                                FleetRole::Member => set(Some(Role::Member), None),
                                FleetRole::Custom => {}
                            }
                        }
                    >
                        {label}
                    </button>
                }
            }
        };
        let machines = (shown_role == FleetRole::Custom).then(|| {
            let rows = directory
                .columns
                .iter()
                .map(|column| {
                    let set = set.clone();
                    let host = column.id.clone();
                    let now = person.roles.get(&column.id).copied();
                    view! {
                        <li class="group-row">
                            <span class="row-title">{column.name.clone()}</span>
                            <select
                                class="value-menu"
                                aria-label=format!("{} on {}", person.name, column.name)
                                on:change=move |ev| {
                                    let role = match event_target_value(&ev).as_str() {
                                        "owner" => Some(Role::Owner),
                                        "member" => Some(Role::Member),
                                        _ => None,
                                    };
                                    set(role, Some(host.clone()));
                                }
                            >
                                <option value="owner" selected=now == Some(Role::Owner)>"Owner"</option>
                                <option value="member" selected=now == Some(Role::Member)>"Member"</option>
                                <option value="none" selected=now.is_none()>"No access"</option>
                            </select>
                        </li>
                    }
                })
                .collect_view();
            view! {
                <SectionHead title="Machines" />
                <ul class="group">{rows}</ul>
            }
        });
        let devices = directory.devices_of(&person);
        let device_rows = devices
            .iter()
            .map(|device| {
                let (ctx, device) = (ctx.clone(), device.clone());
                let row = device.clone();
                let name = person.name.clone();
                let on = people::machines(device.paired.len());
                let subtitle = if device.kind == people::Kind::Terminal {
                    "Signed in with herder login".to_owned()
                } else {
                    format!("On {on}")
                };
                let ask = move |_| {
                    let (ctx, device) = (ctx.clone(), device.clone());
                    confirming.set(Some(Confirming {
                        title: format!("Sign out {name}'s {}?", device.title()),
                        detail: format!(
                            "Sessions open on it stop updating until {name} signs in again \
                             with their passkey."
                        ),
                        verb: "Sign out".to_owned(),
                        run: Callback::new(move |()| {
                            let (task, device) = (ctx.clone(), device.clone());
                            run(&ctx, fp, error, async move {
                                fleet_people::sign_out(&task, &device, None).await
                            });
                        }),
                    }));
                };
                view! { <DeviceRow device=row subtitle=subtitle action=format!("Sign out of {on}…") act=ask /> }
            })
            .collect_view();
        let devices_section = (!devices.is_empty()).then(|| {
            view! {
                <SectionHead title="Devices" count=devices.len() />
                <ul class="group">{device_rows}</ul>
            }
        });
        let merge = {
            let (ctx, person, me) = (ctx.clone(), person.clone(), directory.me.id.clone());
            move |_| {
                let (task, person, me) = (ctx.clone(), person.clone(), me.clone());
                let people = fp.people.get_untracked();
                run(&ctx, fp, error, async move {
                    fleet_people::merge(&task, &people, &person, &me).await
                });
            }
        };
        let remove = {
            let (set, person, place) = (set.clone(), person.clone(), place.clone());
            let devices = devices.len();
            move |_| {
                let set = set.clone();
                let mut detail = format!("{} loses access to {place}.", person.name);
                if devices > 0 {
                    detail.push_str(&format!(
                        " {} signed out of {place}.",
                        if devices == 1 {
                            "Their device is".to_owned()
                        } else {
                            format!("Their {devices} devices are")
                        }
                    ));
                }
                detail.push_str(" Invite them again; they join with the passkey they have.");
                confirming.set(Some(Confirming {
                    title: format!("Remove {} from {place}?", person.name),
                    detail,
                    verb: "Remove".to_owned(),
                    run: Callback::new(move |()| set(None, None)),
                }));
            }
        };
        let help = match shown_role {
            FleetRole::Owner => people::meaning(true),
            FleetRole::Member => people::meaning(false),
            FleetRole::Custom => "",
        };
        Some(view! {
            <p class="secondary-text">{directory.summary(&person)}</p>
            {move || {
                error
                    .get()
                    .map(|why| {
                        view! {
                            <Callout tone="danger" title="That change didn't go through" message=why />
                        }
                    })
            }}
            <div class="field">
                <span class="label">"Role"</span>
                <div class="segmented" role="group" aria-label="Role">
                    {segment(FleetRole::Owner, "Owner on all")}
                    {segment(FleetRole::Member, "Member on all")}
                    {segment(FleetRole::Custom, "Per machine")}
                </div>
                <p class="footnote">{help}</p>
            </div>
            {machines}
            {devices_section}
            <SectionHead title="Same person?" />
            <p class="footnote">
                {format!(
                    "If {0} is you from an earlier setup, fold them into you. Approve with the \
                     passkey {0} was made with.",
                    person.name,
                )}
            </p>
            <button class="secondary small" data-action="its-me" on:click=merge>
                "This is me…"
            </button>
            <ConfirmBox confirming=confirming />
            <div class="sheet-foot">
                <button class="danger-text" data-action="remove-person" on:click=remove>
                    {format!("Remove from {place}…")}
                </button>
            </div>
        })
    };
    // Gone, as after Remove: nothing left to show.
    Effect::new(move |was: Option<bool>| {
        let here = found.with(Option::is_some);
        if was == Some(true) && !here {
            close.run(());
        }
        here
    });
    view! {
        <Sheet title=title close=close kind="person">
            {body}
        </Sheet>
    }
}

/// A device: its glyph, title and line, and one action at its end.
#[component]
pub fn DeviceRow(
    device: Device,
    #[prop(into)] subtitle: String,
    #[prop(into)] action: String,
    act: impl Fn(leptos::ev::MouseEvent) + 'static,
) -> impl IntoView {
    view! {
        <li class="group-row" data-device=device.id.clone()>
            <span class="row-mark" aria-hidden="true">{device.glyph()}</span>
            <span class="row-text">
                <span class="row-title">{device.title()}</span>
                <span class="row-subtitle">{subtitle}</span>
            </span>
            <button class="danger-text small" on:click=act>{action}</button>
        </li>
    }
}

/// A link made: the link itself, its QR code, and until when it works.
#[derive(Clone)]
struct Made {
    link: String,
    summary: String,
    expires_at: Option<Timestamp>,
    failures: Vec<String>,
}

/// Invite a teammate: an optional name, the role, and the machines, then one link that lets
/// them join each machine once with a passkey of their own. Each machine mints its own invite,
/// so the link covers the machines ticked now. Minting asks for your passkey once per machine.
// screen: invite
#[component]
pub fn InviteSheet(ctx: Ctx, only: Option<HostId>, close: Callback<()>) -> impl IntoView {
    let machines: Vec<(HostId, String)> = ctx.machines.with_untracked(|ms| {
        people::invitable(ms)
            .into_iter()
            .map(|m| (m.host_id.clone(), m.name.clone()))
            .collect()
    });
    let picked: RwSignal<BTreeSet<HostId>> = RwSignal::new(match &only {
        Some(host) => BTreeSet::from([host.clone()]),
        None => machines.iter().map(|(h, _)| h.clone()).collect(),
    });
    let name = RwSignal::new(String::new());
    let owner = RwSignal::new(false);
    let made = RwSignal::new(None::<Made>);
    let working = RwSignal::new(false);
    let failures = RwSignal::new(Vec::<String>::new());
    let all: Vec<HostId> = machines.iter().map(|(h, _)| h.clone()).collect();
    let total = all.len();

    let make_ctx = ctx.clone();
    let make = move |_| {
        if working.get_untracked() {
            return;
        }
        working.set(true);
        failures.set(Vec::new());
        let ctx = make_ctx.clone();
        let chosen = picked.get_untracked();
        let (label, owner) = (
            name.get_untracked().trim().to_owned(),
            owner.get_untracked(),
        );
        spawn_local(async move {
            let role = if owner { Role::Owner } else { Role::Member };
            let machines: Vec<_> = ctx
                .client
                .machines()
                .into_iter()
                .filter(|m| chosen.contains(&m.host_id))
                .collect();
            let (people, _) = fleet_people::list(&ctx).await;
            let me = people::me(&ctx.client.machines());
            let by = fleet_people::known(&people, me.as_ref()).map(|p| p.name);
            let mut minted = Vec::new();
            let mut failed = Vec::new();
            for machine in &machines {
                match fleet_people::mint(&ctx, role, machine).await {
                    Ok(m) => minted.push(m),
                    Err(err) => failed.push(format!("{}: {err}", machine.name)),
                }
            }
            working.try_set(false);
            if minted.is_empty() {
                failures.try_set(failed);
                return;
            }
            let names: Vec<String> = minted.iter().map(|m| m.name.clone()).collect();
            let as_role = if owner { "an owner" } else { "a member" };
            made.try_set(Some(Made {
                link: people::invite_link(
                    &minted,
                    owner,
                    by.as_deref(),
                    Some(&label).filter(|l| !l.is_empty()).map(String::as_str),
                ),
                summary: format!("Joins {} as {as_role}.", people::list(&names)),
                expires_at: minted.iter().filter_map(|m| m.expires_at).min(),
                failures: failed,
            }));
        });
    };

    let title = Signal::derive(move || match made.get() {
        Some(_) if !name.get().trim().is_empty() => format!("Invite for {}", name.get().trim()),
        _ => "Invite a teammate".to_owned(),
    });
    let subtitle = Signal::derive(move || match made.get() {
        Some(made) => made.summary,
        None => "They open the link in herder and join with a passkey of their own.".to_owned(),
    });
    let checks = machines
        .iter()
        .map(|(host, machine)| {
            let (on, toggle) = (host.clone(), host.clone());
            view! {
                <li class="group-row">
                    <label class="check">
                        <input
                            type="checkbox"
                            data-machine=host.to_string()
                            prop:checked=move || picked.with(|p| p.contains(&on))
                            on:change=move |ev| {
                                let checked = event_target_checked(&ev);
                                picked.update(|p| {
                                    if checked {
                                        p.insert(toggle.clone());
                                    } else {
                                        p.remove(&toggle);
                                    }
                                });
                            }
                        />
                        <span class="row-title">{machine.clone()}</span>
                    </label>
                </li>
            }
        })
        .collect_view();
    let form = view! {
        <label for="invite-name">"Name " <span class="secondary-text">"(optional)"</span></label>
        <input
            id="invite-name"
            placeholder="Lina"
            autocomplete="off"
            prop:value=move || name.get()
            on:input=move |ev| name.set(event_target_value(&ev))
        />
        <p class="footnote">"Labels the link, so you know who it is for."</p>
        <span class="label">"Role"</span>
        <div class="segmented" role="group" aria-label="Role">
            <button
                class="segment"
                data-role="member"
                aria-pressed=move || (!owner.get()).to_string()
                on:click=move |_| owner.set(false)
            >
                "Member"
            </button>
            <button
                class="segment"
                data-role="owner"
                aria-pressed=move || owner.get().to_string()
                on:click=move |_| owner.set(true)
            >
                "Owner"
            </button>
        </div>
        <p class="footnote">{move || people::meaning(owner.get())}</p>
        <SectionHead title="Machines" />
        {if total == 0 {
            view! { <p class="empty">"You own no connected machine to invite to."</p> }.into_any()
        } else {
            let every = all.clone();
            view! {
                <ul class="group">
                    <li class="group-row">
                        <label class="check">
                            <input
                                type="checkbox"
                                prop:checked=move || picked.with(|p| p.len() == total)
                                on:change=move |ev| {
                                    let all = every.clone();
                                    picked.set(
                                        if event_target_checked(&ev) {
                                            all.into_iter().collect()
                                        } else {
                                            BTreeSet::new()
                                        },
                                    );
                                }
                            />
                            <span class="row-title">"All my machines"</span>
                            <span class="secondary-text">{format!("{total} now")}</span>
                        </label>
                    </li>
                    {checks}
                </ul>
            }
            .into_any()
        }}
        <p class="footnote">"A machine you add later needs its own invite."</p>
        {move || {
            let failed = failures.get();
            (!failed.is_empty())
                .then(|| {
                    view! {
                        <Callout tone="danger" title="No machine made an invite" message=failed.join("\n") />
                    }
                })
        }}
        <div class="sheet-foot">
            {move || working.get().then(|| view! { <Working doing="Making the link…" /> })}
            <button
                class="primary"
                data-action="create-invite"
                disabled=move || picked.with(BTreeSet::is_empty) || working.get()
                on:click=make
            >
                "Create invite link"
            </button>
        </div>
    };
    let form = form.into_any();
    let shown = move || {
        let current = made.get()?;
        let link = current.link.clone();
        let terms = match current.expires_at {
            Some(at) => {
                let left = at.duration_since(Timestamp::now()).as_secs();
                format!("Works once · expires {}", people::expires_in(left))
            }
            None => "Works once".to_owned(),
        };
        Some(view! {
            <QrCode text=link.clone() label="QR code of the invite link" />
            <p class="secondary-text center">{terms}</p>
            <textarea class="mono link" readonly rows="3" data-link="invite" prop:value=link.clone()></textarea>
            {(!current.failures.is_empty())
                .then(|| {
                    view! {
                        <Callout tone="warning" title="Not in this invite" message=current.failures.join("\n") />
                    }
                })}
            <div class="sheet-foot">
                <button class="secondary" on:click=move |_| made.set(None)>"Make another"</button>
                <CopyButton text=link action="copy-invite" />
            </div>
        })
    };
    view! {
        <Sheet title=title subtitle=subtitle close=close kind="invite">
            <Show when=move || made.with(Option::is_some) fallback=move || ()>
                {shown}
            </Show>
            <div class:hidden=move || made.with(Option::is_some)>{form}</div>
        </Sheet>
    }
}
