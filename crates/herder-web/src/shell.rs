//! The window once signed in: the sidebar beside the content, as the Mac's. A narrow window,
//! a phone's, folds the panes: the content alone, with Back to the sidebar.

use herder_protocol::{AccountId, HostId, ScheduleId};
use leptos::prelude::*;

use crate::app::Ctx;
use crate::board::{Board, TaskRow};
use crate::fleet::{self, Kind, Place, Reach, Target};
use crate::hub;
use crate::hub_page_view::HubPage;
use crate::hub_view::{Hub, HubLinks};
use crate::integrations::shows_integrations;
use crate::integrations_view::IntegrationsPage;
use crate::jobs_view::{JobPage, JobsCtx, JobsPage, ScheduledJobsHubs};
use crate::machine_view::MachinePage;
use crate::new_session::{DraftSession, NewSession};
use crate::providers_view::{AccountPage, Providers};
use crate::session_view::{Opened, SessionView};
use crate::shortcuts::Shortcut;
use crate::shortcuts_view::{CheatSheet, ShortcutSettings, Shortcuts};
use crate::skills_view::SkillsPage;
use crate::welcome::AddMachine;

/// What the content pane shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Page {
    /// Every task of the fleet.
    Board,
    /// Every machine with its sessions.
    Fleet,
    /// One machine with its sessions.
    Machine(HostId),
    /// Adding a machine or hub.
    Add,
    /// Where a new session runs.
    New,
    /// A new session's draft.
    Draft(Target),
    /// A session.
    Session(Opened),
    /// Every provider's accounts.
    Providers,
    /// An account of a machine.
    Account(HostId, AccountId),
    /// Integrations and bots.
    Integrations,
    /// The skill library.
    Skills,
    /// The keyboard shortcuts.
    Shortcuts,
    /// The hubs, their machines, and what needs you.
    Hub,
    /// A hub's page.
    HubOf(HostId),
    /// Scheduled jobs: every hub's, or one hub's.
    Jobs(Option<HostId>),
    /// A job of a hub.
    Job(HostId, ScheduleId),
}

/// The window: sidebar and content.
// screen: shell
#[component]
pub fn Shell(ctx: Ctx) -> impl IntoView {
    let page = RwSignal::new(Page::Board);
    // In a narrow window, whether the content shows rather than the sidebar.
    let content = RwSignal::new(true);
    let machines = ctx.machines;
    let ctx_full = ctx.clone();
    let ctx_sidebar = ctx.clone();
    let places = Memo::new(move |_| machines.with(|machines| fleet::places(machines)));
    let open = Callback::new(move |to: Page| {
        page.set(to);
        content.set(true);
    });
    let open_session = Callback::new(move |opened: Opened| open.run(Page::Session(opened)));
    // The keyboard shortcuts, and the cheat sheet that lists them.
    let shortcuts = Shortcuts::load();
    let cheat_sheet = RwSignal::new(false);
    let client = ctx.client.clone();
    shortcuts.listen(Callback::new(move |shortcut| match shortcut {
        Shortcut::NewSession => open.run(Page::New),
        Shortcut::Reconnect => client.wake(),
        Shortcut::CheatSheet => cheat_sheet.update(|shown| *shown = !*shown),
        Shortcut::Settings => open.run(Page::Shortcuts),
        Shortcut::Board => open.run(Page::Board),
        Shortcut::Machines => open.run(Page::Fleet),
        Shortcut::Integrations => open.run(Page::Integrations),
        Shortcut::Skills => open.run(Page::Skills),
    }));
    let title = move || match page.get() {
        Page::Board => "Board".to_owned(),
        Page::Fleet => "Machines".to_owned(),
        Page::New | Page::Draft(_) => "New session".to_owned(),
        Page::Session(_) => String::new(),
        Page::Add => "Add a machine".to_owned(),
        Page::Providers => "Providers".to_owned(),
        Page::Account(..) => "Account".to_owned(),
        Page::Integrations => "Integrations".to_owned(),
        Page::Skills => "Skills".to_owned(),
        Page::Shortcuts => "Keyboard shortcuts".to_owned(),
        Page::Hub => "Hub".to_owned(),
        Page::Jobs(_) => "Scheduled jobs".to_owned(),
        Page::Job(..) => "Job".to_owned(),
        Page::HubOf(host) | Page::Machine(host) => places.with(|places| {
            places
                .iter()
                .find(|place| place.host_id == host)
                .map_or_else(|| "Machine".to_owned(), |place| place.name.clone())
        }),
    };
    let body = move || {
        match page.get() {
        Page::Add => view! {
            <div class="column">
                <AddMachine ctx=ctx.clone() done=Callback::new(move |()| page.set(Page::Fleet)) />
            </div>
        }
        .into_any(),
        Page::Board => view! { <Board places=places open=open_session /> }.into_any(),
        Page::Fleet => view! { <FleetPage places=places only=None open=open_session /> }.into_any(),
        Page::Machine(host) => view! {
            <FleetPage places=places only=Some(host.clone()) open=open_session />
            <MachinePage ctx=ctx.clone() host_id=host />
        }
        .into_any(),
        Page::Providers => view! {
            <Providers
                ctx=ctx.clone()
                open=Callback::new(move |(host, account)| page.set(Page::Account(host, account)))
            />
        }
        .into_any(),
        Page::Account(host, account) => view! {
            <AccountPage
                ctx=ctx.clone()
                host_id=host
                account_id=account
                back=Callback::new(move |()| page.set(Page::Providers))
            />
        }
        .into_any(),
        Page::Hub => view! {
            <Hub
                ctx=ctx.clone()
                links=HubLinks {
                    hub: Callback::new(move |host| open.run(Page::HubOf(host))),
                    machine: Callback::new(move |host| open.run(Page::Machine(host))),
                    providers: Callback::new(move |()| open.run(Page::Providers)),
                }
            />
        }
        .into_any(),
        Page::HubOf(host) => view! {
            <HubPage ctx=ctx.clone() host_id=host open_jobs=Callback::new(move |hub| open.run(Page::Jobs(Some(hub)))) />
        }
        .into_any(),
        Page::Jobs(None) => view! {
            <ScheduledJobsHubs ctx=ctx.clone() open=Callback::new(move |hub| open.run(Page::Jobs(Some(hub)))) />
        }
        .into_any(),
        Page::Jobs(Some(hub)) => {
            let jobs = JobsCtx::new(&ctx, hub.clone());
            view! {
                <JobsPage jobs=jobs open=Callback::new(move |id| open.run(Page::Job(hub.clone(), id))) />
            }
            .into_any()
        }
        Page::Job(hub, id) => {
            let jobs = JobsCtx::new(&ctx, hub.clone());
            view! {
                <JobPage
                    jobs=jobs
                    id=id
                    back=Callback::new(move |()| open.run(Page::Jobs(Some(hub.clone()))))
                    open_session=open_session
                />
            }
            .into_any()
        }
        Page::New => view! {
            <NewSession ctx=ctx.clone() pick=Callback::new(move |target| page.set(Page::Draft(target))) />
        }
        .into_any(),
        Page::Integrations => view! { <IntegrationsPage ctx=ctx.clone() /> }.into_any(),
        Page::Skills => view! { <SkillsPage ctx=ctx.clone() /> }.into_any(),
        Page::Shortcuts => view! { <ShortcutSettings shortcuts=shortcuts /> }.into_any(),
        // A session and a draft fill the pane: the transcript scrolls above the composer.
        Page::Draft(_) | Page::Session(_) => ().into_any(),
    }
    };
    let full = move || {
        let ctx = ctx_full.clone();
        match page.get() {
            Page::Draft(target) => Some(
                view! { <DraftSession ctx=ctx target=target opened=open_session /> }.into_any(),
            ),
            Page::Session(opened) => Some(
                view! {
                    <SessionView ctx=ctx opened=opened back=Callback::new(move |()| content.set(false)) open=open_session />
                }
                .into_any(),
            ),
            _ => None,
        }
    };
    let filled = move || matches!(page.get(), Page::Draft(_) | Page::Session(_));
    let headed = move || !matches!(page.get(), Page::Session(_));
    let cheat = move || {
        cheat_sheet.get().then(|| {
            view! {
                <CheatSheet
                    shortcuts=shortcuts
                    close=Callback::new(move |()| cheat_sheet.set(false))
                    customize=Callback::new(move |()| {
                        cheat_sheet.set(false);
                        open.run(Page::Shortcuts);
                    })
                />
            }
        })
    };
    let owner = Signal::derive(move || machines.with(|m| shows_integrations(m)));
    view! {
        {cheat}
        <div class="shell" class:content-open=move || content.get()>
            <Sidebar ctx=ctx_sidebar.clone() places=places page=page open=open owner=owner cheat_sheet=cheat_sheet />
            <main class="content">
                <Show when=headed>
                    <header class="pane-header">
                        <button class="back" on:click=move |_| content.set(false)>
                            <span aria-hidden="true">"‹ "</span>
                            "Back"
                        </button>
                        <h1>{title}</h1>
                    </header>
                </Show>
                <Show when=filled fallback=move || view! { <div class="pane-body">{body.clone()}</div> }>
                    {full.clone()}
                </Show>
            </main>
        </div>
    }
}

/// The sidebar: the fleet, each machine with what waits for the person and what runs, and
/// Add machine at the foot.
// screen: sidebar
#[component]
fn Sidebar(
    ctx: Ctx,
    places: Memo<Vec<Place>>,
    page: RwSignal<Page>,
    open: Callback<Page>,
    owner: Signal<bool>,
    cheat_sheet: RwSignal<bool>,
) -> impl IntoView {
    let machines = ctx.machines;
    // Scheduled jobs live on hubs: one hub's opens at once, several are listed first.
    let hubs = Memo::new(move |_| {
        machines.with(|m| {
            m.iter()
                .filter(|m| hub::is_hub(m))
                .map(|m| m.host_id.clone())
                .collect::<Vec<_>>()
        })
    });
    let rows = move || {
        places
            .get()
            .into_iter()
            .map(|place| {
                let host = place.host_id.clone();
                let selected = {
                    let host = host.clone();
                    move || page.get() == Page::Machine(host.clone())
                };
                let (waiting, running) = (place.waiting(), place.running());
                view! {
                    <li>
                        <button
                            class="row"
                            class:selected=selected
                            data-host=host.to_string()
                            on:click=move |_| open.run(Page::Machine(host.clone()))
                        >
                            <ReachMark reach=place.reach.clone() />
                            <span class="row-name">{place.name.clone()}</span>
                            {(waiting > 0)
                                .then(|| view! { <span class="badge needs-you">{waiting}</span> })}
                            {(running > 0)
                                .then(|| view! { <span class="badge running">{running}</span> })}
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <nav class="sidebar" aria-label="Fleet">
            <div class="sidebar-top">
                <span class="brand-mark" aria-hidden="true"></span>
                <span class="brand">"herder"</span>
            </div>
            <ul class="rows">
                <li>
                    <button
                        class="row"
                        class:selected=move || matches!(page.get(), Page::New | Page::Draft(_))
                        data-action="new-session"
                        on:click=move |_| open.run(Page::New)
                    >
                        <span class="row-icon" aria-hidden="true">"✎"</span>
                        <span class="row-name">"New session"</span>
                    </button>
                </li>
                <li>
                    <button
                        class="row"
                        class:selected=move || page.get() == Page::Board
                        data-action="board"
                        on:click=move |_| open.run(Page::Board)
                    >
                        <span class="row-icon" aria-hidden="true">"☰"</span>
                        <span class="row-name">"Board"</span>
                    </button>
                </li>
                <li>
                    <button
                        class="row"
                        class:selected=move || page.get() == Page::Fleet
                        on:click=move |_| open.run(Page::Fleet)
                    >
                        <span class="row-icon" aria-hidden="true">"▦"</span>
                        <span class="row-name">"All machines"</span>
                    </button>
                </li>
                <li>
                    <button
                        class="row"
                        class:selected=move || matches!(page.get(), Page::Providers | Page::Account(..))
                        data-action="providers"
                        on:click=move |_| open.run(Page::Providers)
                    >
                        <span class="row-icon" aria-hidden="true">"⚿"</span>
                        <span class="row-name">"Providers"</span>
                    </button>
                </li>
                <Show when=move || owner.get()>
                    <li>
                        <button
                            class="row"
                            class:selected=move || page.get() == Page::Integrations
                            data-action="integrations"
                            on:click=move |_| open.run(Page::Integrations)
                        >
                            <span class="row-icon" aria-hidden="true">"⌘"</span>
                            <span class="row-name">"Integrations"</span>
                        </button>
                    </li>
                </Show>
                <li>
                    <button
                        class="row"
                        class:selected=move || page.get() == Page::Skills
                        data-action="skills"
                        on:click=move |_| open.run(Page::Skills)
                    >
                        <span class="row-icon" aria-hidden="true">"✦"</span>
                        <span class="row-name">"Skills"</span>
                    </button>
                </li>
                <li>
                    <button
                        class="row"
                        class:selected=move || matches!(page.get(), Page::Hub | Page::HubOf(_))
                        data-action="hub"
                        on:click=move |_| open.run(Page::Hub)
                    >
                        <span class="row-icon" aria-hidden="true">"◎"</span>
                        <span class="row-name">"Hub"</span>
                    </button>
                </li>
                <Show when=move || hubs.with(|h| !h.is_empty())>
                    <li>
                        <button
                            class="row"
                            class:selected=move || matches!(page.get(), Page::Jobs(_) | Page::Job(..))
                            data-action="jobs"
                            on:click=move |_| open.run(Page::Jobs(match &hubs.get()[..] {
                                [one] => Some(one.clone()),
                                _ => None,
                            }))
                        >
                            <span class="row-icon" aria-hidden="true">"◷"</span>
                            <span class="row-name">"Scheduled jobs"</span>
                        </button>
                    </li>
                </Show>
            </ul>
            <h2 class="section-heading">"Machines"</h2>
            <ul class="rows machines">{rows}</ul>
            <div class="sidebar-foot">
                <button
                    class="row add"
                    class:selected=move || page.get() == Page::Add
                    data-action="add-machine"
                    on:click=move |_| open.run(Page::Add)
                >
                    <span class="row-icon" aria-hidden="true">"+"</span>
                    <span class="row-name">"Add machine"</span>
                </button>
                <button
                    class="row"
                    class:selected=move || page.get() == Page::Shortcuts
                    data-action="cheat-sheet"
                    on:click=move |_| cheat_sheet.set(true)
                >
                    <span class="row-icon" aria-hidden="true">"⌨"</span>
                    <span class="row-name">"Keyboard shortcuts"</span>
                </button>
            </div>
        </nav>
    }
}

/// The machines, or the one `only` names, each with its sessions; a session opens.
#[component]
fn FleetPage(
    places: Memo<Vec<Place>>,
    only: Option<HostId>,
    open: Callback<Opened>,
) -> impl IntoView {
    move || {
        let shown: Vec<Place> = places
            .get()
            .into_iter()
            .filter(|place| only.as_ref().is_none_or(|host| &place.host_id == host))
            .collect();
        if shown.is_empty() {
            return view! { <p class="empty">"No machines yet."</p> }.into_any();
        }
        shown
            .into_iter()
            .map(|place| view! { <MachineCard place=place open=open /> })
            .collect_view()
            .into_any()
    }
}

/// One machine: its name, what it is, whether it is reached, and its sessions.
#[component]
fn MachineCard(place: Place, open: Callback<Opened>) -> impl IntoView {
    let kind = match &place.kind {
        Kind::Machine => "Machine".to_owned(),
        Kind::Hub => "Hub".to_owned(),
        Kind::BehindHub(hub) => format!("Through {hub}"),
    };
    let reach = match &place.reach {
        Reach::Online => "Online".to_owned(),
        Reach::Connecting => "Connecting…".to_owned(),
        Reach::Offline(Some(why)) => format!("Offline · {why}"),
        Reach::Offline(None) => "Offline".to_owned(),
    };
    let count = match place.sessions.len() {
        0 => "No sessions".to_owned(),
        1 => "1 session".to_owned(),
        n => format!("{n} sessions"),
    };
    let sessions = place
        .sessions
        .iter()
        .map(|row| view! { <TaskRow row=row.clone() machine=place.name.clone() open=open /> })
        .collect_view();
    view! {
        <section class="card machine" data-host=place.host_id.to_string()>
            <header class="card-header">
                <ReachMark reach=place.reach.clone() />
                <div>
                    <h2>{place.name.clone()}</h2>
                    <p class="secondary-text">{format!("{kind} · {reach} · {count}")}</p>
                </div>
            </header>
            <ul class="sessions">{sessions}</ul>
        </section>
    }
}

/// A dot for whether a machine is reached: a colour and a shape, never colour alone.
#[component]
fn ReachMark(reach: Reach) -> impl IntoView {
    let (class, label) = match reach {
        Reach::Online => ("online", "Online"),
        Reach::Connecting => ("connecting", "Connecting"),
        Reach::Offline(_) => ("offline", "Offline"),
    };
    view! { <span class=format!("reach {class}") title=label aria-label=label></span> }
}
