//! The inspector beside a session: what happened turn by turn, the agents it started and what
//! they reported, and its details; and the sub-agents the vendor's CLI ran inside it.

use herder_protocol::{ItemBody, ItemId};
use leptos::prelude::*;

use crate::markdown;
use crate::session::{Entry, duration, mode_label, tool_summary};
use crate::session_parts::AgentReports;
use crate::session_view::Here;
use crate::transcript::{self, Moment, Outcome};

/// A page of the inspector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Activity,
    Agents,
    Details,
}

/// The inspector: Activity, Agents while the session started any, and Details.
// screen: inspector
#[component]
pub fn Inspector(here: Here) -> impl IntoView {
    let (ui, live) = (here.ui, here.live);
    let has_agents = Memo::new(move |_| {
        live.len.track();
        live.session
            .with_value(|s| s.entries.iter().any(|e| matches!(e, Entry::Child { .. })))
    });
    // The Agents page goes with the session's last agent.
    Effect::new(move |_| {
        if !has_agents.get() && ui.inspector.get_untracked() == Some(Tab::Agents) {
            ui.inspector.set(Some(Tab::Activity));
        }
    });
    let tab = move |which: Tab, label: &'static str| {
        view! {
            <button
                role="tab"
                class="segment"
                class:selected=move || ui.inspector.get() == Some(which)
                aria-selected=move || (ui.inspector.get() == Some(which)).to_string()
                data-tab=label.to_lowercase()
                on:click=move |_| ui.inspector.set(Some(which))
            >
                {label}
            </button>
        }
    };
    view! {
        <aside class="inspector" aria-label="Inspector">
            <header class="inspector-head">
                <div class="segmented" role="tablist">
                    {tab(Tab::Activity, "Activity")}
                    <Show when=move || has_agents.get()>{tab(Tab::Agents, "Agents")}</Show>
                    {tab(Tab::Details, "Details")}
                </div>
                <button class="icon-button" title="Close" aria-label="Close the inspector" on:click=move |_| ui.inspector.set(None)>
                    "×"
                </button>
            </header>
            <div class="inspector-body">
                {move || match ui.inspector.get() {
                    Some(Tab::Agents) => view! { <AgentReports here=here /> }.into_any(),
                    Some(Tab::Details) => view! { <Details here=here /> }.into_any(),
                    _ => view! { <Activity here=here /> }.into_any(),
                }}
            </div>
        </aside>
    }
}

/// The session's turns, newest first, each with what happened in it.
#[component]
fn Activity(here: Here) -> impl IntoView {
    let live = here.live;
    let running = live.running();
    move || {
        live.len.track();
        let (groups, prs) = live
            .session
            .with_value(|s| (transcript::groups(&s.entries), s.prs.clone()));
        let turns = groups.iter().filter(|g| g.turn.is_some()).count();
        let newest = groups.len().saturating_sub(1);
        let rows = groups
            .into_iter()
            .enumerate()
            .rev()
            .map(|(at, group)| {
                let mut lines: Vec<(String, &'static str)> = group
                    .moments
                    .into_iter()
                    .map(|moment| match moment {
                        Moment::Prompt { text, agent } => (text, if agent { "agent-prompt" } else { "prompt" }),
                        Moment::Tools(tools) => (
                            tools
                                .into_iter()
                                .map(|(name, n)| if n > 1 { format!("{name} ×{n}") } else { name })
                                .collect::<Vec<_>>()
                                .join(", "),
                            "tools",
                        ),
                        Moment::Completed(took) => (took.map_or_else(|| "Completed".to_owned(), |t| format!("Completed · {}", duration(t))), "done"),
                        Moment::Interrupted(took) => (took.map_or_else(|| "Interrupted".to_owned(), |t| format!("Interrupted · {}", duration(t))), "stopped"),
                        Moment::Failed(why) => (format!("Failed · {why}"), "failed"),
                        Moment::Switched(text) | Moment::Resolved(text) => (text, "quiet"),
                        Moment::Spawned(task) => (format!("Started {task}"), "quiet"),
                        Moment::Reported(summary) => (format!("Reported: {summary}"), "quiet"),
                        Moment::Pr(number) => (
                            match prs.iter().find(|pr| pr.number == number) {
                                Some(pr) => format!("#{number} linked · {}", pr.title),
                                None => format!("#{number} linked"),
                            },
                            "quiet",
                        ),
                    })
                    .collect();
                if at == newest && running.get() {
                    lines.push(("Running".to_owned(), "running"));
                }
                let lines = lines
                    .into_iter()
                    .map(|(text, class)| view! { <li class=format!("moment {class}")>{text}</li> })
                    .collect_view();
                view! {
                    <section class="turn">
                        {group.turn.map(|n| view! { <h3 class="section-heading">{format!("Turn {n}")}</h3> })}
                        <ul class="moments">{lines}</ul>
                    </section>
                }
            })
            .collect_view();
        view! {
            <p class="secondary-text turns-count">{if turns == 1 { "1 turn".to_owned() } else { format!("{turns} turns") }}</p>
            {rows}
        }
    }
}

/// Where the session runs, and its figures.
#[component]
fn Details(here: Here) -> impl IntoView {
    let live = here.live;
    move || {
        live.len.track();
        let machine = here
            .machine
            .with(|m| m.as_ref().map(|m| m.0.clone()))
            .unwrap_or_default();
        let (facts, stats) = live.session.with_value(|s| {
            (
                vec![
                    ("Machine", machine),
                    ("Model", s.model.clone()),
                    (
                        "Account",
                        s.account_id
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default(),
                    ),
                    ("Permissions", mode_label(s.permission_mode).to_owned()),
                    ("Branch", s.branch.clone()),
                    ("Worktree", s.worktree.clone()),
                ],
                transcript::stats(&s.entries),
            )
        });
        let facts = facts
            .into_iter()
            .map(|(name, value)| {
                let value = if value.is_empty() {
                    "—".to_owned()
                } else {
                    value
                };
                view! {
                    <div class="fact">
                        <dt class="secondary-text">{name}</dt>
                        <dd class="mono">{value}</dd>
                    </div>
                }
            })
            .collect_view();
        let tiles = [
            ("Turns", stats.turns.to_string()),
            ("Working", duration(stats.working)),
            ("Prompts", stats.prompts.to_string()),
            ("Tools", stats.calls().to_string()),
        ]
        .into_iter()
        .map(|(name, value)| {
            view! {
                <div class="tile">
                    <span class="tile-value">{value}</span>
                    <span class="tile-name secondary-text">{name}</span>
                </div>
            }
        })
        .collect_view();
        let most = stats.tools.first().map_or(1, |(_, n)| *n).max(1);
        let tools_heading = if stats.tools.len() > 8 {
            format!("top 8 of {}", stats.tools.len())
        } else {
            String::new()
        };
        let tools = (!stats.tools.is_empty()).then(|| {
            let rows = stats
                .tools
                .iter()
                .take(8)
                .map(|(name, n)| {
                    let width = format!("{}%", n * 100 / most);
                    view! {
                        <li class="tool-bar">
                            <span class="tool-bar-name">{name.clone()}</span>
                            <span class="bar"><span class="bar-fill" style:width=width></span></span>
                            <span class="tool-bar-count secondary-text">{*n}</span>
                        </li>
                    }
                })
                .collect_view();
            view! {
                <h3 class="section-heading">"Tools" <span class="trailing">{tools_heading}</span></h3>
                <ul class="tool-bars">{rows}</ul>
            }
        });
        view! {
            <dl class="facts">{facts}</dl>
            <div class="tiles">{tiles}</div>
            <h3 class="section-heading">
                "Turns"
                <span class="trailing">{format!("{} done · {} stopped · {} failed", stats.completed, stats.interrupted, stats.failed)}</span>
            </h3>
            {tools}
        }
    }
}

/// A sub-agent the session's CLI ran, as a card in the transcript that opens its page.
#[component]
pub fn SubAgentCard(here: Here, at: usize, call: ItemId) -> impl IntoView {
    let live = here.live;
    let running = live.running();
    let shown = call.clone();
    let agent = Memo::new(move |_| {
        live.len.track();
        let running = running.get();
        live.session
            .with_value(|s| transcript::sub_agent(&s.entries, &call, running))
    });
    move || {
        let agent = agent.get()?;
        let (badge, status) = agent.state();
        let title = agent.title();
        let shown = shown.clone();
        Some(view! {
            <button
                class="entry sub-agent-card"
                data-entry=at
                title=format!("Open sub-agent: {title}, {status}")
                on:click=move |_| here.ui.sub_agent.set(Some(shown.clone()))
            >
                <span class=format!("tool-state {}", outcome_class(agent.outcome)) aria-hidden="true"></span>
                <span class="child-text">
                    <span class="child-title">{title.clone()}</span>
                    <span class="child-caption secondary-text">
                        {agent.kind.clone().unwrap_or_else(|| "Sub-agent".to_owned())}
                        {format!(" · {status}")}
                    </span>
                </span>
                <span class="badge">{badge}</span>
                <span class="chevron" aria-hidden="true">"›"</span>
            </button>
        })
    }
}

fn outcome_class(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Running => "running",
        Outcome::Ok => "done",
        Outcome::Failed => "failed",
        Outcome::Unknown => "idle",
    }
}

/// A sub-agent's page: its task, its own transcript and its result.
// screen: native-agent
#[component]
pub fn AgentPage(here: Here) -> impl IntoView {
    let (ui, live) = (here.ui, here.live);
    let running = live.running();
    let task_open = RwSignal::new(false);
    let close = move || ui.sub_agent.set(None);
    move || {
        let call = ui.sub_agent.get()?;
        live.len.track();
        let found = live
            .session
            .with_value(|s| transcript::sub_agent(&s.entries, &call, running.get()));
        let body = match found {
            None => {
                view! { <p class="empty">"This sub-agent is no longer available."</p> }.into_any()
            }
            Some(agent) => {
                let (badge, status) = agent.state();
                let mut kind = agent.kind.clone().unwrap_or_else(|| "Sub-agent".to_owned());
                if let Some(model) = &agent.model {
                    kind.push_str(&format!(" · {model}"));
                }
                let long = agent.prompt.len() > 420 || agent.prompt.lines().count() > 6;
                let prompt = agent.prompt.clone();
                let task = (!prompt.is_empty()).then(|| view! {
                    <h3 class="section-heading">"Task"</h3>
                    <div class="agent-task" class:folded=move || long && !task_open.get()>{prompt.clone()}</div>
                    {long.then(|| view! {
                        <button class="link" on:click=move |_| task_open.update(|o| *o = !*o)>
                            {move || if task_open.get() { "Show less" } else { "Show more" }}
                        </button>
                    })}
                });
                let items = live.session.with_value(|s| {
                    agent
                        .items
                        .iter()
                        .filter_map(|at| match s.entries.get(*at) {
                            Some(Entry::Item(item)) => Some(item.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                });
                let count = items.len();
                let transcript_rows = if items.is_empty() {
                    let text = if agent.outcome == Outcome::Running && !agent.background {
                        "Waiting for the agent’s first message…"
                    } else {
                        "No messages from this agent were recorded."
                    };
                    view! { <p class="secondary-text">{text}</p> }.into_any()
                } else {
                    items
                        .into_iter()
                        .map(|item| match item.body {
                            ItemBody::AssistantMessage { text } | ItemBody::UserMessage { text, .. } => {
                                view! { <div class="entry assistant markdown" inner_html=markdown::html(&text)></div> }.into_any()
                            }
                            ItemBody::ToolCall { name, input } => view! {
                                <div class="entry tool">
                                    <span class="tool-name">{name}</span>
                                    " "
                                    <span class="tool-summary mono">{tool_summary(&input)}</span>
                                </div>
                            }
                            .into_any(),
                            ItemBody::ToolResult { output, .. } => view! { <pre class="tool-output">{output}</pre> }.into_any(),
                            ItemBody::Reasoning { text } => view! { <p class="entry reasoning secondary-text">{text}</p> }.into_any(),
                            ItemBody::Unknown => ().into_any(),
                        })
                        .collect_view()
                        .into_any()
                };
                let failed = agent.outcome == Outcome::Failed;
                let result = match &agent.result {
                    Some((text, _)) if !text.trim().is_empty() => {
                        view! { <div class="markdown agent-result" inner_html=markdown::html(text)></div> }.into_any()
                    }
                    _ => {
                        let text = match (agent.outcome, agent.background) {
                            (Outcome::Running, false) => "Working. The result appears here when the agent finishes.",
                            (Outcome::Running, true) => "Running in the background. The parent conversation gets the result when the agent finishes.",
                            (Outcome::Unknown, true) => "Launched in the background. herder has not recorded its result; the parent conversation gets it when the agent finishes.",
                            (Outcome::Ok, _) => "Completed without a result.",
                            (Outcome::Failed, _) => "Failed without saying why.",
                            (Outcome::Unknown, false) => "Stopped without a result.",
                        };
                        view! { <p class="secondary-text">{text}</p> }.into_any()
                    }
                };
                let took = live.session.with_value(|s| {
                    let start = s.added_at(&agent.call)?;
                    let end = agent.items.last().and_then(|at| match s.entries.get(*at) {
                        Some(Entry::Item(item)) => s.added_at(&item.id),
                        _ => None,
                    });
                    s.took(&agent.call)
                        .or_else(|| end.map(|end| end.as_second() - start.as_second()))
                });
                view! {
                    <header class="viewer-head">
                        <div>
                            <p class="secondary-text">{kind}</p>
                            <h2>{agent.title()}</h2>
                        </div>
                        <span class="badge" title=status>{badge}</span>
                        {took.map(|t| view! { <span class="secondary-text" title="Time the agent ran">{duration(t)}</span> })}
                        <button class="icon-button" aria-label="Close" title="Close" on:click=move |_| close()>"×"</button>
                    </header>
                    <div class="viewer-body agent-body">
                        {task}
                        <h3 class="section-heading">"Transcript" <span class="trailing">{count}</span></h3>
                        <div class="agent-transcript">{transcript_rows}</div>
                        <h3 class="section-heading">{if failed { "Error" } else { "Result" }}</h3>
                        {result}
                        <p class="secondary-text footnote">"The parent conversation manages this agent. Answer it or steer it from there."</p>
                    </div>
                }
                .into_any()
            }
        };
        Some(view! {
            <div class="sheet-backdrop" on:click=move |_| close()></div>
            <div class="viewer agent-page" role="dialog" aria-label="Sub-agent">{body}</div>
        })
    }
}
