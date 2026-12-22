//! The window's lists as the Mac's draw them: a list's sort menu, its sections of tasks with
//! the person's own agent pinned on top, a project's tasks and Chats, the line that says open
//! work waits on an offline machine, and the demo's band.

use herder_protocol::{CommandBody, CommandResult, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsValue;

use crate::app::Ctx;
use crate::board::TaskRow;
use crate::fleet::{self, SessionRow};
use crate::lists::{self, Listed, Sort};
use crate::session_view::Opened;

/// The person's agent as its hub names it, and why none runs when none does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentInfo {
    pub name: String,
    pub waiting: Option<String>,
}

/// Where the Board's sort is kept in this browser, and a project's list's and Chats'.
pub const BOARD_SORT: &str = "herder.boardSort";
pub const SESSIONS_SORT: &str = "herder.sessionsSort";

/// The sort kept under `key`, else the default.
pub fn kept_sort(key: &str) -> Sort {
    storage()
        .and_then(|storage| storage.get_item(key).ok().flatten())
        .and_then(|title| Sort::named(&title))
        .unwrap_or_default()
}

/// Keeps `sort` under `key`; a browser that keeps nothing sorts by the default next time.
pub fn keep_sort(key: &str, sort: Sort) {
    if let Some(storage) = storage() {
        // Private browsing may refuse it: the sort holds for this page only.
        let _ = storage.set_item(key, sort.title());
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// The day `at` falls on, in the browser's time zone: "Today", "Yesterday", the weekday within
/// a week, else the date.
pub fn day(at: Timestamp) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    // Milliseconds since 1970 fit an f64 exactly for any date a session has.
    let then = js_sys::Date::new(&JsValue::from_f64(at.as_millisecond() as f64));
    let now = js_sys::Date::new_0();
    let midnight = |date: &js_sys::Date| {
        js_sys::Date::new_with_year_month_day(
            date.get_full_year(),
            i32::try_from(date.get_month()).unwrap_or_default(),
            i32::try_from(date.get_date()).unwrap_or_default(),
        )
        .get_time()
    };
    // Whole days between the two midnights; a day of a clock change is an hour short or long.
    let ago = ((midnight(&now) - midnight(&then)) / 86_400_000.0).round() as i64;
    let month = MONTHS
        .get(usize::try_from(then.get_month()).unwrap_or_default())
        .copied()
        .unwrap_or_default();
    match ago {
        ..1 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        2..7 => DAYS
            .get(usize::try_from(then.get_day()).unwrap_or_default())
            .copied()
            .unwrap_or_default()
            .to_owned(),
        _ if then.get_full_year() == now.get_full_year() => {
            format!("{month} {}", then.get_date())
        }
        _ => format!("{month} {}, {}", then.get_date(), then.get_full_year()),
    }
}

/// A list's sort menu: its choices, the one picked ticked.
// screen: board-sort
#[component]
pub fn SortMenu(sort: RwSignal<Sort>, choices: [Sort; 3]) -> impl IntoView {
    let options = choices
        .into_iter()
        .map(|choice| {
            view! {
                <option value=choice.title() selected=move || sort.get() == choice>
                    {choice.title()}
                </option>
            }
        })
        .collect_view();
    view! {
        <label class="sort-menu" title=move || format!("Sort the list: {}", sort.get().title())>
            <span class="sort-icon" aria-hidden="true">"⇅"</span>
            <span class="visually-hidden">"Sort by"</span>
            <select
                data-action="sort"
                aria-label="Sort by"
                prop:value=move || sort.get().title()
                on:change=move |ev| {
                    if let Some(picked) = Sort::named(&event_target_value(&ev))
                        .filter(|picked| choices.contains(picked))
                    {
                        sort.set(picked);
                    }
                }
            >
                {options}
            </select>
        </label>
    }
}

/// A list's tasks: the person's agent pinned on top, then each section under its heading.
/// `empty` says why there is nothing.
#[component]
pub fn Tasks(
    listed: Memo<Listed>,
    agent: Signal<Option<AgentInfo>>,
    open: Callback<Opened>,
    empty: &'static str,
) -> impl IntoView {
    let pinned = move || {
        let info = agent.get()?;
        let row = listed.with(|listed| listed.agent.clone());
        (row.is_some() || info.waiting.is_some()).then(|| {
            view! { <PersonalAgentRow info=info row=row.map(|(row, _)| row) open=open /> }
        })
    };
    let sections = move || {
        let listed = listed.get();
        if listed.sections.is_empty() {
            let shown = listed.agent.is_some() && agent.with(Option::is_some);
            return (!shown)
                .then(|| view! { <p class="empty">{empty}</p> })
                .into_any();
        }
        listed
            .sections
            .into_iter()
            .map(|section| {
                let rows = section
                    .tasks
                    .into_iter()
                    .map(|(row, machine)| view! { <TaskRow row=row machine=machine open=open /> })
                    .collect_view();
                let heading = (!section.heading.is_empty()).then(|| {
                    view! {
                        <h2 class="section-heading" class:attention=section.waiting>
                            {section.heading}
                        </h2>
                    }
                });
                view! {
                    <section class="board-section">
                        {heading}
                        <ul class="sessions card">{rows}</ul>
                    </section>
                }
            })
            .collect_view()
            .into_any()
    };
    view! {
        <div class="task-list">
            {pinned}
            {sections}
        </div>
    }
}

/// A project's tasks, or the chats: its sort, then its tasks; a chat pins the person's agent.
// screen: project-sessions
#[component]
pub fn ProjectSessions(
    listed: Memo<Listed>,
    sort: RwSignal<Sort>,
    agent: Signal<Option<AgentInfo>>,
    open: Callback<Opened>,
    chats: bool,
) -> impl IntoView {
    let empty = if chats {
        "No chats yet. Start one with New session."
    } else {
        "No sessions in this project yet."
    };
    view! {
        <div class="list-tools">
            <SortMenu sort=sort choices=Sort::SESSIONS />
        </div>
        <Tasks listed=listed agent=agent open=open empty=empty />
    }
}

/// The person's agent, pinned at the top of the Board and the chats: its name, and what it is
/// about, or why none runs. It opens the agent's session when one runs.
// screen: personal-agent-row
#[component]
pub fn PersonalAgentRow(
    info: AgentInfo,
    row: Option<SessionRow>,
    open: Callback<Opened>,
) -> impl IntoView {
    let line = lists::agent_line(row.as_ref(), info.waiting.as_deref());
    let attention = row.is_none();
    let opened = row.as_ref().map(|row| Opened {
        via: row.via.clone(),
        session_id: herder_protocol::SessionId::new(row.id.clone()),
    });
    let glyph = row
        .as_ref()
        .map_or("idle", |row| fleet::status_class(row.status));
    view! {
        <ul class="sessions card personal-agent" data-session=row.map(|row| row.id)>
            <li class="session">
                <button
                    class="task-row"
                    data-action="personal-agent"
                    title=info.name.clone()
                    disabled=opened.is_none()
                    on:click=move |_| {
                        if let Some(opened) = opened.clone() {
                            open.run(opened);
                        }
                    }
                >
                    <span class=format!("agent-mark {glyph}") aria-hidden="true">"◉"</span>
                    <span class="task-text">
                        <span class="agent-top">
                            <span class="session-title">{info.name.clone()}</span>
                            <span class="agent-tag secondary-text">"Your agent"</span>
                        </span>
                        <span class="task-line secondary-text" class:attention=attention>{line}</span>
                    </span>
                </button>
            </li>
        </ul>
    }
}

/// Asks the hub the person's agent lives on for its name and why none runs, whenever that hub
/// or the agent's session changes; `None` with no such hub.
pub fn follow_agent(ctx: &Ctx, agent_session: Memo<Option<String>>) -> RwSignal<Option<AgentInfo>> {
    let info = RwSignal::new(None::<AgentInfo>);
    let machines = ctx.machines;
    let hub = Memo::new(move |_| {
        machines.with(|machines| lists::agent_hub(machines).map(|hub| hub.host_id.clone()))
    });
    let client = ctx.client.clone();
    Effect::new(move |_| {
        let _ = agent_session.get();
        let Some(hub) = hub.get() else {
            info.set(None);
            return;
        };
        let client = client.clone();
        spawn_local(async move {
            if let Ok(CommandResult::PersonalAgent { agent }) =
                client.send(hub, CommandBody::GetPersonalAgent).await
            {
                info.set(agent.enabled.then_some(AgentInfo {
                    name: agent.name,
                    waiting: agent.waiting,
                }));
            }
        });
    });
    info
}

/// The one thing the sidebar says about the machines: that open work waits on one that is
/// offline; nothing while all is well. It opens that machine's page, or Machines for several.
// screen: stalled-work
#[component]
pub fn StalledWork(ctx: Ctx, open: Callback<Option<herder_protocol::HostId>>) -> impl IntoView {
    let machines = ctx.machines;
    let stalled = Memo::new(move |_| {
        machines.with(|machines| {
            let line = lists::stalled_line(machines)?;
            let one = match lists::stalled(machines).as_slice() {
                [(machine, _)] => Some(machine.host_id.clone()),
                _ => None,
            };
            Some((line, one))
        })
    });
    move || {
        stalled.get().map(|(line, one)| {
            view! {
                <button
                    class="stalled-work"
                    data-action="stalled-work"
                    title=line.clone()
                    on:click=move |_| open.run(one.clone())
                >
                    <span class="reach offline" aria-hidden="true"></span>
                    <span class="stalled-line">{line.clone()}</span>
                </button>
            }
        })
    }
}

/// The band across the top of the demo: that it is one, and the way out.
// screen: demo-banner
#[component]
pub fn DemoBanner(leave: Callback<()>) -> impl IntoView {
    view! {
        <div class="demo-banner" role="status">
            <span class="badge demo">"Demo"</span>
            <span class="secondary-text demo-text">"Sample machines and sessions, to look around."</span>
            <button class="secondary small" data-action="leave-demo" on:click=move |_| leave.run(())>
                "Leave demo"
            </button>
        </div>
    }
}
