//! The Board: every machine's tasks in one list, what waits for the person first, and the row
//! each task is everywhere it is listed.

use leptos::prelude::*;

use crate::fleet::{self, SessionRow};
use crate::lists::{Listed, Sort};
use crate::lists_view::{AgentInfo, SortMenu, Tasks};
use crate::session_view::Opened;

/// The Board (`BoardView`): every task of the fleet but the chats, what waits for the person
/// first, then the rest in the sections its sort makes; the person's own agent pinned on top.
/// A task opens its session.
// screen: board
#[component]
pub fn Board(
    listed: Memo<Listed>,
    sort: RwSignal<Sort>,
    agent: Signal<Option<AgentInfo>>,
    open: Callback<Opened>,
) -> impl IntoView {
    view! {
        <div class="list-tools">
            <SortMenu sort=sort choices=Sort::BOARD />
        </div>
        <Tasks listed=listed agent=agent open=open empty="No tasks yet. Start one with New session." />
    }
}

/// A task (`TaskListRow`): its state's glyph, its title, and under it the machine and what it
/// is doing.
// screen: task-row
#[component]
pub fn TaskRow(row: SessionRow, machine: String, open: Callback<Opened>) -> impl IntoView {
    let opened = Opened {
        via: row.via.clone(),
        session_id: herder_protocol::SessionId::new(row.id.clone()),
    };
    view! {
        <li class="session" data-session=row.id.clone()>
            <button class="task-row" on:click=move |_| open.run(opened.clone())>
                <span class=format!("glyph {}", fleet::status_class(row.status)) aria-hidden="true"></span>
                <span class="task-text">
                    <span class="session-title">{row.title.clone()}</span>
                    <span class="task-line secondary-text">
                        {format!("{machine} · {}", fleet::status_text(row.status))}
                    </span>
                </span>
            </button>
        </li>
    }
}
