//! Activity: the sidebar's row while there are jobs, and the Activity panel it opens, as the
//! Mac app's — the jobs grouped as Needs you, Running and Done, with Clear finished; a job opens
//! its terminal's panel in place ([`crate::activity`]).

use leptos::prelude::*;

use crate::activity::{self, Summary};
use crate::app::Ctx;
use crate::providers_view::{LoginPanel, Run};
use crate::sheet::Sheet;

/// How every job stands, as the machines list the accounts the logins add.
fn summary(ctx: &Ctx) -> Summary {
    let machines = ctx.machines;
    let standings: Vec<_> = ctx
        .runs
        .list
        .with(|list| machines.with(|m| list.iter().map(|run| run.standing(m)).collect()));
    Summary::new(&standings)
}

/// The sidebar's Activity row, hidden with no jobs: how many run, amber while one waits on
/// the person.
#[component]
pub fn ActivityRow(ctx: Ctx, open: Callback<()>) -> impl IntoView {
    let shown = Memo::new(move |_| summary(&ctx));
    move || {
        let summary = shown.get();
        (summary.total > 0).then(|| {
            view! {
                <button
                    class="row"
                    class:needs-you=summary.needs_you
                    data-action="activity"
                    title=if summary.needs_you { "A job needs you" } else { "Logins and installs" }
                    on:click=move |_| open.run(())
                >
                    <span class="row-icon" aria-hidden="true">
                        {if summary.open > 0 { "◔" } else if summary.failed { "!" } else { "✓" }}
                    </span>
                    <span class="row-name">{summary.title()}</span>
                </button>
            }
        })
    }
}

/// The Activity list, and in its place the job picked.
// screen: activity
#[component]
pub fn ActivityPanel(ctx: Ctx, close: Callback<()>) -> impl IntoView {
    let picked = RwSignal::new(None::<u64>);
    let runs = ctx.runs;
    let machines = ctx.machines;
    let body = move || {
        let list = runs.list.get();
        if let Some(run) = picked
            .get()
            .and_then(|key| list.iter().find(|run| run.key == key).cloned())
        {
            return view! {
                <button class="link back-link" on:click=move |_| picked.set(None)>"‹ Activity"</button>
                <LoginPanel ctx=ctx.clone() run=run runs=runs />
            }
            .into_any();
        }
        if list.is_empty() {
            return view! {
                <div class="empty-state">
                    <h2>"No activity"</h2>
                    <p class="secondary-text">"Installs and logins you start show here."</p>
                </div>
            }
            .into_any();
        }
        let items: Vec<(activity::Standing, Run)> =
            machines.with(|m| list.into_iter().map(|run| (run.standing(m), run)).collect());
        let finished = items.iter().any(|(s, _)| s.group == activity::Group::Done);
        let groups = activity::grouped(items)
            .into_iter()
            .map(|(group, members)| {
                let count = members.len();
                let rows = members
                    .into_iter()
                    .map(|(standing, run)| {
                        let key = run.key;
                        let tone = if standing.failed {
                            "danger"
                        } else if standing.group == activity::Group::NeedsYou {
                            "warning"
                        } else if standing.group == activity::Group::Running {
                            "info"
                        } else {
                            "success"
                        };
                        view! {
                            <li>
                                <button class="list-row" data-run=key.to_string() on:click=move |_| picked.set(Some(key))>
                                    <span class=format!("dot {tone}") aria-hidden="true"></span>
                                    <span class="list-row-text">
                                        <span class="list-row-title">{run.title()}</span>
                                        <span class="list-row-detail">{standing.text}</span>
                                    </span>
                                    <span class="chevron" aria-hidden="true">"›"</span>
                                </button>
                            </li>
                        }
                    })
                    .collect_view();
                view! {
                    <section class="group" data-group=group.title()>
                        <h2 class="group-title">{format!("{} · {count}", group.title())}</h2>
                        <ul class="list">{rows}</ul>
                    </section>
                }
            })
            .collect_view();
        view! {
            {finished.then(|| view! {
                <div class="actions">
                    <button class="secondary small" data-action="clear-finished" on:click=move |_| runs.clear_finished()>
                        "Clear finished"
                    </button>
                </div>
            })}
            {groups}
        }
        .into_any()
    };
    view! {
        <Sheet title=Signal::stored("Activity".to_owned()) close=close kind="activity">
            {body}
        </Sheet>
    }
}
