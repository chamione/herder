//! The window once signed in: the sidebar beside the content, as the Mac's. A narrow window,
//! a phone's, folds the panes: the content alone, with Back to the sidebar.

use herder_protocol::{AccountId, HostId, ProjectId, ScheduleId, Timestamp};
use leptos::prelude::*;

use crate::activity_view::{ActivityPanel, ActivityRow};
use crate::app::Ctx;
use crate::approve::{ActionRequests, ApprovePage};
use crate::board::{Board, TaskRow};
use crate::bots_view::BotSessions;
use crate::fleet::{self, Kind, Place, Reach, Target};
use crate::folder_browser::AddProject;
use crate::hub;
use crate::hub_area::{HubSection, HubTabs};
use crate::hub_page_view::HubPage;
use crate::hub_view::{Hub, HubLinks};
use crate::integrations::shows_integrations;
use crate::integrations_view::IntegrationsPage;
use crate::jobs_view::{JobPage, JobsCtx, JobsPage, ScheduledJobsHubs};
use crate::lists::{self, List, Recency, Sort};
use crate::lists_view::{
    self, BOARD_SORT, DemoBanner, ProjectSessions, SESSIONS_SORT, StalledWork,
};
use crate::machine_view::MachinePage;
use crate::new_session::{DraftSession, NewSession};
use crate::people_view::PeoplePage;
use crate::project_settings_view::{ProjectList, ProjectSettingsPage};
use crate::providers_view::{AccountPage, Providers};
use crate::session_view::{Opened, SessionView};
use crate::shortcuts::Shortcut;
use crate::shortcuts_view::{CheatSheet, ShortcutSettings, Shortcuts};
use crate::skills_view::SkillsPage;
use crate::welcome::AddMachine;
use crate::you::{RecoveryPage, YouPage};

/// What the content pane shows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Page {
    /// Every task of the fleet.
    Board,
    /// The sessions about no project.
    Chats,
    /// One project's tasks.
    Project(ProjectId),
    /// Every machine with its sessions.
    Fleet,
    /// One machine with its sessions.
    Machine(HostId),
    /// Adding a machine or hub.
    Add,
    /// Where a new session runs.
    New,
    /// Adding a project, from a machine's folders, to start a session in.
    AddProject,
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
    /// The hubs, their machines, and what needs you: the Hub area's Overview.
    Hub,
    /// Your devices: the Hub area's Devices.
    HubDevices,
    /// A hub's page.
    HubOf(HostId),
    /// Scheduled jobs: every hub's, or one hub's.
    Jobs(Option<HostId>),
    /// A job of a hub.
    Job(HostId, ScheduleId),
    /// The people on every machine, or on one.
    People(Option<HostId>),
    /// You: your passkeys and devices.
    You,
    /// If you lose your devices.
    Recovery,
    /// Approving another device's sign-in.
    Approve,
    /// The bots' conversations.
    BotSessions,
    /// A project's settings.
    ProjectSettings(ProjectId),
}

/// The Hub area's section `page` is in, for one of its pages: the pages that had sidebar
/// entries of their own (All machines, Providers) open in it, under their tab.
fn hub_section(page: &Page) -> Option<HubSection> {
    match page {
        Page::Hub | Page::HubOf(_) => Some(HubSection::Overview),
        Page::HubDevices => Some(HubSection::Devices),
        Page::Fleet | Page::Machine(_) | Page::Add => Some(HubSection::Machines),
        Page::Providers | Page::Account(..) => Some(HubSection::Providers),
        _ => None,
    }
}

/// The window: sidebar and content, under the demo's band in the demo, which `leave_demo`
/// leaves.
// screen: shell
#[component]
pub fn Shell(ctx: Ctx, #[prop(optional)] leave_demo: Option<Callback<()>>) -> impl IntoView {
    let page = RwSignal::new(Page::Board);
    // In a narrow window, whether the content shows rather than the sidebar.
    let content = RwSignal::new(true);
    let machines = ctx.machines;
    let ctx_full = ctx.clone();
    let ctx_sidebar = ctx.clone();
    let ctx_requests = ctx.clone();
    let places = Memo::new(move |_| machines.with(|machines| fleet::places(machines)));
    let open = Callback::new(move |to: Page| {
        page.set(to);
        content.set(true);
    });
    let open_session = Callback::new(move |opened: Opened| open.run(Page::Session(opened)));
    // The keyboard shortcuts, and the cheat sheet that lists them.
    let shortcuts = Shortcuts::load();
    let cheat_sheet = RwSignal::new(false);
    let activity = RwSignal::new(false);
    let activity_ctx = ctx.clone();
    let row_ctx = ctx.clone();
    let client = ctx.client.clone();
    let shell = NodeRef::<leptos::html::Div>::new();
    shortcuts.listen(
        shell,
        Callback::new(move |shortcut| match shortcut {
            Shortcut::NewSession => open.run(Page::New),
            Shortcut::Reconnect => client.wake(),
            Shortcut::CheatSheet => cheat_sheet.update(|shown| *shown = !*shown),
            Shortcut::Settings => open.run(Page::Shortcuts),
            Shortcut::Board => open.run(Page::Board),
            Shortcut::Machines => open.run(Page::Fleet),
            Shortcut::Integrations => open.run(Page::Integrations),
            Shortcut::Skills => open.run(Page::Skills),
        }),
    );

    // The lists: their sorts, kept in this browser, and when each session was seen working.
    let board_sort = RwSignal::new(lists_view::kept_sort(BOARD_SORT));
    let sessions_sort = RwSignal::new(lists_view::kept_sort(SESSIONS_SORT));
    Effect::new(move |_| lists_view::keep_sort(BOARD_SORT, board_sort.get()));
    Effect::new(move |_| lists_view::keep_sort(SESSIONS_SORT, sessions_sort.get()));
    let recency = RwSignal::new(Recency::default());
    Effect::new(move |_| {
        places.with(|places| recency.update(|recency| recency.observe(places, Timestamp::now())));
    });
    let listed = move |list: List, sort: RwSignal<Sort>| {
        Memo::new(move |_| {
            places.with(|places| {
                recency.with(|recency| {
                    lists::list(places, &list, sort.get(), recency, lists_view::day)
                })
            })
        })
    };
    let board = listed(List::Board, board_sort);
    let chats = listed(List::Chats, sessions_sort);
    let project = Memo::new(move |_| match page.get() {
        Page::Project(id) => Some(id),
        _ => None,
    });
    let project_list = Memo::new(move |_| {
        let Some(id) = project.get() else {
            return lists::Listed::default();
        };
        places.with(|places| {
            recency.with(|recency| {
                lists::list(
                    places,
                    &List::Project(id),
                    sessions_sort.get(),
                    recency,
                    lists_view::day,
                )
            })
        })
    });
    let projects = Memo::new(move |_| {
        machines.with(|machines| places.with(|places| lists::projects(machines, places)))
    });
    let agent_session =
        Memo::new(move |_| board.with(|b| b.agent.as_ref().map(|(row, _)| row.id.clone())));
    let agent = Signal::from(lists_view::follow_agent(&ctx, agent_session));

    let title = move || match page.get() {
        Page::Board => "Board".to_owned(),
        Page::Chats => "Chats".to_owned(),
        Page::Project(id) => projects.with(|projects| {
            projects
                .iter()
                .find(|project| project.project_id == id)
                .map_or_else(|| id.to_string(), |project| project.name.clone())
        }),
        Page::Fleet | Page::Providers | Page::Hub | Page::HubDevices => "Hub".to_owned(),
        Page::New | Page::Draft(_) => "New session".to_owned(),
        Page::AddProject => "Add a project".to_owned(),
        Page::Session(_) => String::new(),
        Page::Add => "Add a machine".to_owned(),
        Page::Account(..) => "Account".to_owned(),
        Page::Integrations => "Integrations".to_owned(),
        Page::Skills => "Skills".to_owned(),
        Page::Shortcuts => "Keyboard shortcuts".to_owned(),
        Page::People(_) => "People".to_owned(),
        Page::You => "You".to_owned(),
        Page::Recovery => "If you lose your devices".to_owned(),
        Page::Approve => "Approve a sign-in".to_owned(),
        Page::Jobs(_) => "Scheduled jobs".to_owned(),
        Page::Job(..) => "Job".to_owned(),
        Page::BotSessions => "Bots".to_owned(),
        Page::ProjectSettings(_) => "Project settings".to_owned(),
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
        Page::Board => view! { <Board listed=board sort=board_sort agent=agent open=open_session /> }.into_any(),
        Page::Chats => view! {
            <ProjectSessions listed=chats sort=sessions_sort agent=agent open=open_session chats=true />
        }
        .into_any(),
        Page::Project(_) => view! {
            <ProjectSessions
                listed=project_list
                sort=sessions_sort
                agent=Signal::stored(None)
                open=open_session
                chats=false
            />
        }
        .into_any(),
        Page::Fleet => view! { <FleetPage places=places only=None open=open_session people=open /> }.into_any(),
        Page::Machine(host) => view! {
            <FleetPage places=places only=Some(host.clone()) open=open_session people=open />
            <MachinePage ctx=ctx.clone() host_id=host.clone() />
            <ProjectList ctx=ctx.clone() host_id=host open=Callback::new(move |id| page.set(Page::ProjectSettings(id))) />
        }
        .into_any(),
        Page::ProjectSettings(project_id) => view! {
            <ProjectSettingsPage
                ctx=ctx.clone()
                project_id=project_id
                open_skills=Callback::new(move |()| page.set(Page::Skills))
            />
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
        Page::People(only) => view! {
            <PeoplePage ctx=ctx.clone() only=only open_you=Callback::new(move |()| open.run(Page::You)) />
        }
        .into_any(),
        Page::You => view! {
            <YouPage
                ctx=ctx.clone()
                recovery=Callback::new(move |()| open.run(Page::Recovery))
                approve=Callback::new(move |()| open.run(Page::Approve))
            />
        }
        .into_any(),
        Page::HubDevices => view! {
            <YouPage
                ctx=ctx.clone()
                recovery=Callback::new(move |()| open.run(Page::Recovery))
                approve=Callback::new(move |()| open.run(Page::Approve))
                devices_only=true
            />
        }
        .into_any(),
        Page::Recovery => view! { <RecoveryPage ctx=ctx.clone() /> }.into_any(),
        Page::Approve => view! { <ApprovePage ctx=ctx.clone() /> }.into_any(),
        Page::New => view! {
            <NewSession
                ctx=ctx.clone()
                pick=Callback::new(move |target| page.set(Page::Draft(target)))
                add_project=Callback::new(move |()| page.set(Page::AddProject))
            />
        }
        .into_any(),
        Page::AddProject => view! {
            <AddProject ctx=ctx.clone() added=Callback::new(move |target| page.set(Page::Draft(target))) />
        }
        .into_any(),
        Page::Integrations => view! { <IntegrationsPage ctx=ctx.clone() /> }.into_any(),
        Page::Skills => view! { <SkillsPage ctx=ctx.clone() /> }.into_any(),
        Page::Shortcuts => view! { <ShortcutSettings shortcuts=shortcuts /> }.into_any(),
        Page::BotSessions => view! { <BotSessions machines=machines open=open_session /> }.into_any(),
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
    // Built once on entering the Hub area, so moving between its pages keeps the tabs.
    let current = Memo::new(move |_| hub_section(&page.get()));
    let in_hub = Memo::new(move |_| current.get().is_some());
    let to = Callback::new(move |section| {
        open.run(match section {
            HubSection::Overview => Page::Hub,
            HubSection::Devices => Page::HubDevices,
            HubSection::Machines => Page::Fleet,
            HubSection::Providers => Page::Providers,
        })
    });
    let hub_tabs = move || {
        in_hub
            .get()
            .then(|| view! { <HubTabs current=current open=to /> })
    };
    let requests = ctx_requests;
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
    let stalled = Callback::new(move |host: Option<HostId>| {
        open.run(host.map_or(Page::Fleet, Page::Machine));
    });
    let bots = Signal::derive(move || {
        machines.with(|m| {
            m.iter()
                .flat_map(|m| &m.sessions)
                .any(|s| s.origin.is_some())
        })
    });
    let activity_panel = move || {
        activity.get().then(|| {
            view! {
                <ActivityPanel ctx=activity_ctx.clone() close=Callback::new(move |()| activity.set(false)) />
            }
        })
    };
    view! {
        {cheat}
        {activity_panel}
        {leave_demo.map(|leave| view! { <DemoBanner leave=leave /> })}
        <div class="shell" node_ref=shell class:content-open=move || content.get() class:demo=leave_demo.is_some()>
            <Sidebar
                ctx=ctx_sidebar.clone()
                places=places
                projects=projects
                page=page
                open=open
                owner=owner
                bots=bots
                cheat_sheet=cheat_sheet
                stalled=stalled
            >
                <ActivityRow ctx=row_ctx.clone() open=Callback::new(move |()| activity.set(true)) />
            </Sidebar>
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
                <Show when=filled fallback=move || view! { <div class="pane-body">{hub_tabs}{body.clone()}</div> }>
                    {full.clone()}
                </Show>
            </main>
            <ActionRequests ctx=requests />
        </div>
    }
}

/// The sidebar: the lists, each project with what waits for the person and what runs, the
/// fleet's machines likewise, and at the foot the line on stalled work and Add machine.
// screen: sidebar
#[component]
fn Sidebar(
    ctx: Ctx,
    places: Memo<Vec<Place>>,
    projects: Memo<Vec<lists::ProjectEntry>>,
    page: RwSignal<Page>,
    open: Callback<Page>,
    owner: Signal<bool>,
    bots: Signal<bool>,
    cheat_sheet: RwSignal<bool>,
    stalled: Callback<Option<HostId>>,
    /// The Activity row, at the foot.
    children: Children,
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
    let project_rows = move || {
        projects
            .get()
            .into_iter()
            .map(|project| {
                let id = project.project_id.clone();
                let selected = {
                    let id = id.clone();
                    move || page.get() == Page::Project(id.clone())
                };
                view! {
                    <li>
                        <button
                            class="row"
                            class:selected=selected
                            data-project=id.to_string()
                            on:click=move |_| open.run(Page::Project(id.clone()))
                        >
                            <span class="row-icon" aria-hidden="true">"▤"</span>
                            <span class="row-name">{project.name.clone()}</span>
                            {(project.waiting > 0)
                                .then(|| view! { <span class="badge needs-you">{project.waiting}</span> })}
                            {(project.running > 0)
                                .then(|| view! { <span class="badge running">{project.running}</span> })}
                        </button>
                    </li>
                }
            })
            .collect_view()
    };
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
                        class:selected=move || matches!(page.get(), Page::New | Page::AddProject | Page::Draft(_))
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
                        class:selected=move || page.get() == Page::Chats
                        data-action="chats"
                        on:click=move |_| open.run(Page::Chats)
                    >
                        <span class="row-icon" aria-hidden="true">"◌"</span>
                        <span class="row-name">"Chats"</span>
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
                <Show when=move || bots.get()>
                    <li>
                        <button
                            class="row"
                            class:selected=move || page.get() == Page::BotSessions
                            data-action="bot-sessions"
                            on:click=move |_| open.run(Page::BotSessions)
                        >
                            <span class="row-icon" aria-hidden="true">"☺"</span>
                            <span class="row-name">"Bots"</span>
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
                        // A machine's page and Add machine mark their own rows instead.
                        class:selected=move || {
                            let page = page.get();
                            hub_section(&page).is_some()
                                && !matches!(page, Page::Machine(_) | Page::Add)
                        }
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
                <li>
                    <button
                        class="row"
                        class:selected=move || page.get() == Page::People(None)
                        data-action="people"
                        on:click=move |_| open.run(Page::People(None))
                    >
                        <span class="row-icon" aria-hidden="true">"☺"</span>
                        <span class="row-name">"People"</span>
                    </button>
                </li>
            </ul>
            <Show when=move || projects.with(|projects| !projects.is_empty())>
                <h2 class="section-heading">"Projects"</h2>
                <ul class="rows projects">{project_rows}</ul>
            </Show>
            <h2 class="section-heading">"Machines"</h2>
            <ul class="rows machines">{rows}</ul>
            <div class="sidebar-foot">
                <StalledWork ctx=ctx.clone() open=stalled />
                {children()}
                <button
                    class="row"
                    class:selected=move || matches!(page.get(), Page::You | Page::Recovery | Page::Approve)
                    data-action="you"
                    on:click=move |_| open.run(Page::You)
                >
                    <span class="row-icon" aria-hidden="true">"◉"</span>
                    <span class="row-name">"You"</span>
                </button>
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
    people: Callback<Page>,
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
            .map(|place| view! { <MachineCard place=place open=open people=people /> })
            .collect_view()
            .into_any()
    }
}

/// One machine: its name, what it is, whether it is reached, and its sessions.
#[component]
fn MachineCard(place: Place, open: Callback<Opened>, people: Callback<Page>) -> impl IntoView {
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
                {(!matches!(place.kind, Kind::BehindHub(_)))
                    .then(|| {
                        let host = place.host_id.clone();
                        view! {
                            <button
                                class="secondary small card-action"
                                data-action="machine-people"
                                on:click=move |_| people.run(Page::People(Some(host.clone())))
                            >
                                "People"
                            </button>
                        }
                    })}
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
