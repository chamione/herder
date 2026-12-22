//! The Board: every machine's tasks in one list, what waits for the person first, and the row
//! each task is everywhere it is listed.

use leptos::prelude::*;

use crate::fleet::{self, Place, SessionRow};
use crate::session_view::Opened;

/// The Board (`BoardView`): every task of the fleet in three sections, waiting for you,
/// working, and the rest. A task opens its session.
// screen: board
#[component]
pub fn Board(places: Memo<Vec<Place>>, open: Callback<Opened>) -> impl IntoView {
    move || {
        let sections = places.with(|places| fleet::board(places));
        if sections.is_empty() {
            return view! {
                <p class="empty">"No tasks yet. Start one with New session."</p>
            }
            .into_any();
        }
        sections
            .into_iter()
            .map(|section| {
                let rows = section
                    .tasks
                    .into_iter()
                    .map(|(row, machine)| view! { <TaskRow row=row machine=machine open=open /> })
                    .collect_view();
                view! {
                    <section class="board-section">
                        <h2 class="section-heading">{section.heading}</h2>
                        <ul class="sessions card">{rows}</ul>
                    </section>
                }
            })
            .collect_view()
            .into_any()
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
