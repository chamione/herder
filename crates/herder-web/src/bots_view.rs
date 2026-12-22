//! A bot's details, as the Mac app's and the Linux app's (`linux/src/bots.rs`): a person's
//! switches (`PersonSheet`), the bot's instructions and memory (`Knowledge`, opening
//! `KnowledgeSheet`), and the bots' conversations (`BotSessions`). Each change applies as made;
//! what they show is [`crate::bots`].

use herder_protocol::{BotFact, BotId, CommandBody, CommandResult, FactId, HostId, UserId};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::board::TaskRow;
use crate::bots::{self, Facts, Switch};
use crate::integrations::{BotRole, kind_label};
use crate::integrations_view::{Bots, send};
use crate::session_view::Opened;
use crate::sheet::{Confirm, Sheet};

/// A person's switches on a bot, the herder user they act as, and removing them.
// screen: bot-person
#[component]
pub fn PersonSheet(
    bots: Bots,
    host_id: HostId,
    bot_id: BotId,
    person: String,
    close: Callback<()>,
) -> impl IntoView {
    let user = {
        let (bots, host_id, bot_id, person) = (
            bots.clone(),
            host_id.clone(),
            bot_id.clone(),
            person.clone(),
        );
        Memo::new(move |_| {
            bots.bot(&host_id, &bot_id)
                .and_then(|bot| bot.allow.into_iter().find(|u| u.external_user_id == person))
        })
    };
    let bot_name =
        untrack(|| bots.bot(&host_id, &bot_id)).map_or_else(|| bot_id.to_string(), |bot| bot.name);
    let change = {
        let (bots, host_id, bot_id, person) = (
            bots.clone(),
            host_id.clone(),
            bot_id.clone(),
            person.clone(),
        );
        move |apply: Box<dyn FnOnce(&mut herder_protocol::BotUser)>| {
            let person = person.clone();
            bots.change(&host_id, &bot_id, move |bot| {
                if let Some(user) = bot.allow.iter_mut().find(|u| u.external_user_id == person) {
                    apply(user);
                }
            });
        }
    };
    let name = user.with_untracked(|u| u.as_ref().map(|u| u.display_name.clone()));
    let name = name.unwrap_or_else(|| person.clone());
    let switches = Switch::ALL
        .into_iter()
        .map(|switch| {
            let (title, detail) = switch.text(&name, &bot_name);
            let change = change.clone();
            let on = move || user.with(|u| u.clone().is_some_and(|mut u| *switch.of(&mut u)));
            view! {
                <label class="list-row field" data-switch=switch.key()>
                    <span class="list-row-text">
                        <span class="list-row-title">{title}</span>
                        <span class="list-row-detail">{detail}</span>
                    </span>
                    <input
                        type="checkbox"
                        role="switch"
                        prop:checked=on
                        on:change=move |ev| {
                            let checked = event_target_checked(&ev);
                            change(Box::new(move |user| *switch.of(user) = checked));
                        }
                    />
                </label>
            }
        })
        .collect_view();
    // The machine's people, any of whom the person may act as.
    let people = RwSignal::new(Vec::<(UserId, String)>::new());
    {
        let (ctx, host_id) = (bots.ctx.clone(), host_id.clone());
        spawn_local(async move {
            if let Ok(CommandResult::People { people: listed }) =
                send(&ctx, &host_id, CommandBody::ListPeople).await
            {
                people.set(
                    listed
                        .into_iter()
                        .map(|p| (UserId::new(p.person_id.as_str()), p.name))
                        .collect(),
                );
            }
        });
    }
    let options = move || {
        let linked = user.with(|u| u.as_ref().and_then(|u| u.user_id.clone()));
        let mut listed = people.get();
        // One the machine no longer has keeps their id.
        if let Some(id) = &linked
            && !listed.iter().any(|(known, _)| known == id)
        {
            listed.push((id.clone(), id.to_string()));
        }
        let none = view! { <option value="" selected=linked.is_none()>"None"</option> };
        let rest = listed
            .into_iter()
            .map(|(id, name)| {
                let selected = linked.as_ref() == Some(&id);
                view! { <option value=id.to_string() selected=selected>{name}</option> }
            })
            .collect_view();
        (none, rest)
    };
    let pick_user = {
        let change = change.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            let picked = (!picked.is_empty()).then(|| UserId::new(picked));
            change(Box::new(move |user| user.user_id = picked));
        }
    };
    let role = move || {
        user.with(|u| {
            u.as_ref()
                .map(|u| format!("Role: {}", BotRole::of(u).label()))
        })
    };
    let removing = RwSignal::new(false);
    let machine = bots.ctx.machines.with_untracked(|m| {
        m.iter()
            .find(|m| m.host_id == host_id)
            .map_or_else(|| host_id.to_string(), |m| m.name.clone())
    });
    let confirm = {
        let (bots, host_id, bot_id, person, name, bot_name) = (
            bots.clone(),
            host_id.clone(),
            bot_id.clone(),
            person.clone(),
            name.clone(),
            bot_name.clone(),
        );
        move || {
            removing.get().then(|| {
                let undo = format!("To undo, add them again with member ID {person}.");
                let (bots, host_id, bot_id, person) =
                    (bots.clone(), host_id.clone(), bot_id.clone(), person.clone());
                let remove = Callback::new(move |()| {
                    removing.set(false);
                    let person = person.clone();
                    bots.change(&host_id, &bot_id, move |bot| {
                        bot.allow.retain(|u| u.external_user_id != person);
                    });
                    close.run(());
                });
                view! {
                    <Confirm
                        title=format!("Remove {name}?")
                        verb="Remove"
                        scope=format!("Removes {name} from {bot_name} on {machine}.")
                        consequences=vec![format!(
                            "{name} can no longer start sessions or approve requests through {bot_name}."
                        )]
                        irreversible=undo
                        confirm=remove
                        close=Callback::new(move |()| removing.set(false))
                    />
                }
            })
        }
    };
    view! {
        <Sheet title=Signal::stored(name.clone()) close=close kind="bot-person">
            <p class="secondary-text mono">{person.clone()}</p>
            <div class="list form">{switches}</div>
            <div class="list form">
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"herder user"</span>
                        <span class="list-row-detail">"Agents act for them with this user’s role"</span>
                    </span>
                    <select name="herder-user" on:change=pick_user>{options}</select>
                </label>
            </div>
            <p class="footnote" data-role="">{role}</p>
            <div class="actions">
                <button class="destructive" data-action="remove-person" on:click=move |_| removing.set(true)>
                    "Remove…"
                </button>
                <button class="primary" data-action="done" on:click=move |_| close.run(())>"Done"</button>
            </div>
        </Sheet>
        {confirm}
    }
}

/// Asks the machine `command` about the bot's memory; what it holds after.
async fn ask_memory(
    bots: &Bots,
    host_id: &HostId,
    command: CommandBody,
) -> Result<Vec<BotFact>, String> {
    match send(&bots.ctx, host_id, command).await? {
        CommandResult::BotMemory { memory, .. } => Ok(memory.facts),
        _ => Err("The machine did not say what the bot remembers.".to_owned()),
    }
}

/// A bot page's sheets, and what they show: the person whose switches are open, whether the
/// instructions and memory are, and what the bot remembers. The page redraws whenever the
/// machine lists the bot again; these outlive that.
#[derive(Clone, Copy)]
pub struct Details {
    pub person: RwSignal<Option<String>>,
    knowledge: RwSignal<bool>,
    facts: RwSignal<Facts>,
}

impl Details {
    /// The bot's, asking the machine what it remembers.
    pub fn new(bots: &Bots, host_id: &HostId, bot_id: &BotId) -> Self {
        let facts = RwSignal::new(None as Facts);
        let (bots, host_id, bot_id) = (bots.clone(), host_id.clone(), bot_id.clone());
        spawn_local(async move {
            let asked = ask_memory(&bots, &host_id, CommandBody::GetBotMemory { bot_id }).await;
            facts.set(Some(asked));
        });
        Self {
            person: RwSignal::new(None),
            knowledge: RwSignal::new(false),
            facts,
        }
    }
}

/// The bot page's Knowledge group: its instructions and what it remembers, each a row that
/// opens the sheet with both.
#[component]
pub fn Knowledge(bot: herder_protocol::Bot, details: Details) -> impl IntoView {
    let open = details.knowledge;
    let facts = details.facts;
    let instructions = bots::instructions_summary(bot.instructions.as_deref());
    view! {
        <section class="group">
            <h2 class="group-title">"Knowledge"</h2>
            <div class="list">
                <button class="list-row" data-action="open-instructions" on:click=move |_| open.set(true)>
                    <span class="list-row-text">
                        <span class="list-row-title">"Instructions"</span>
                        <span class="list-row-detail">{instructions}</span>
                    </span>
                    <span class="chevron" aria-hidden="true">"›"</span>
                </button>
                <button class="list-row" data-action="open-memory" on:click=move |_| open.set(true)>
                    <span class="list-row-text">
                        <span class="list-row-title">"Memory"</span>
                        <span class="list-row-detail">{move || facts.with(bots::memory_summary)}</span>
                    </span>
                    <span class="chevron" aria-hidden="true">"›"</span>
                </button>
            </div>
        </section>
    }
}

/// The bot page's open sheet, if any: a person's, or the instructions and memory.
#[component]
pub fn DetailSheets(bots: Bots, host_id: HostId, bot_id: BotId, details: Details) -> impl IntoView {
    let person = {
        let (bots, host_id, bot_id) = (bots.clone(), host_id.clone(), bot_id.clone());
        move || {
            details.person.get().map(|person| {
                view! {
                    <PersonSheet
                        bots=bots.clone()
                        host_id=host_id.clone()
                        bot_id=bot_id.clone()
                        person=person
                        close=Callback::new(move |()| details.person.set(None))
                    />
                }
            })
        }
    };
    let knowledge = move || {
        details.knowledge.get().then(|| {
            view! {
                <KnowledgeSheet
                    bots=bots.clone()
                    host_id=host_id.clone()
                    bot_id=bot_id.clone()
                    facts=details.facts
                    close=Callback::new(move |()| details.knowledge.set(false))
                />
            }
        })
    };
    view! { {person} {knowledge} }
}

/// A bot's instructions and memory, as one sheet: the instructions its owners write, then the
/// facts it keeps, each edited in place or deleted, with where it was learned.
// screen: bot-knowledge
#[component]
fn KnowledgeSheet(
    bots: Bots,
    host_id: HostId,
    bot_id: BotId,
    facts: RwSignal<Facts>,
    close: Callback<()>,
) -> impl IntoView {
    let bot = untrack(|| bots.bot(&host_id, &bot_id));
    let bot_name = bot
        .as_ref()
        .map_or_else(|| bot_id.to_string(), |b| b.name.clone());
    let machine = bots.ctx.machines.with_untracked(|m| {
        m.iter()
            .find(|m| m.host_id == host_id)
            .map_or_else(|| host_id.to_string(), |m| m.name.clone())
    });
    let saved = RwSignal::new(
        bot.as_ref()
            .and_then(|b| b.instructions.clone())
            .unwrap_or_default(),
    );
    let text = RwSignal::new(saved.get_untracked());
    let problem = move || text.with(|t| bots::instructions_problem(t));
    let changed = move || text.get() != saved.get();
    let save = {
        let (bots, host_id, bot_id) = (bots.clone(), host_id.clone(), bot_id.clone());
        move |_| {
            if problem().is_some() {
                return;
            }
            let trimmed = text.get_untracked().trim().to_owned();
            saved.set(trimmed.clone());
            text.set(trimmed.clone());
            bots.change(&host_id, &bot_id, move |bot| {
                bot.instructions = (!trimmed.is_empty()).then_some(trimmed);
            });
        }
    };
    let error = RwSignal::new(None::<String>);
    let editing = RwSignal::new(None::<FactId>);
    // Sends a command about the memory, then shows what it holds after; a refusal shows under
    // it, the memory as it was.
    let run = {
        let (bots, host_id) = (bots.clone(), host_id.clone());
        Callback::new(move |command: CommandBody| {
            let (bots, host_id) = (bots.clone(), host_id.clone());
            error.set(None);
            spawn_local(async move {
                match ask_memory(&bots, &host_id, command).await {
                    Ok(list) => {
                        editing.set(None);
                        facts.set(Some(Ok(list)));
                    }
                    Err(why) if facts.try_with_untracked(Option::is_none) == Some(true) => {
                        facts.set(Some(Err(why)));
                    }
                    Err(why) => error.set(Some(why)),
                }
            });
        })
    };
    let adding = RwSignal::new(String::new());
    let add = {
        let bot_id = bot_id.clone();
        move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            let fact = adding.get_untracked().trim().to_owned();
            if fact.is_empty() {
                return;
            }
            adding.set(String::new());
            run.run(CommandBody::SetBotFact {
                bot_id: bot_id.clone(),
                fact_id: None,
                text: fact,
            });
        }
    };
    let deleting = RwSignal::new(None::<BotFact>);
    let clearing = RwSignal::new(false);
    let list =
        {
            let bot_id = bot_id.clone();
            move || {
                // A fact being edited draws as a field.
                editing.track();
                match facts.get() {
            None => view! { <div class="list-row empty">"Asking the machine…"</div> }.into_any(),
            Some(Err(why)) => view! { <div class="list-row error">{why}</div> }.into_any(),
            Some(Ok(list)) if list.is_empty() => view! {
                <div class="list-row empty">
                    "Nothing yet. The bot saves what future conversations need as it learns it."
                </div>
            }
            .into_any(),
            Some(Ok(list)) => {
                let now = herder_protocol::Timestamp::now();
                list.into_iter()
                    .map(|fact| {
                        view! {
                            <FactRow
                                fact=fact
                                now=now
                                bot_id=bot_id.clone()
                                editing=editing
                                deleting=deleting
                                run=run
                            />
                        }
                    })
                    .collect_view()
                    .into_any()
            }
        }
            }
        };
    let count =
        move || facts.with(|f| f.as_ref().and_then(|f| f.as_ref().ok()).map_or(0, Vec::len));
    let title = move || match count() {
        0 => "Memory".to_owned(),
        n => format!("Memory · {n}"),
    };
    let delete_confirm = {
        let (bot_id, bot_name, machine) = (bot_id.clone(), bot_name.clone(), machine.clone());
        move || {
            deleting.get().map(|fact| {
                let bot_id = bot_id.clone();
                let id = fact.id.clone();
                view! {
                    <Confirm
                        title="Delete this fact?"
                        verb="Delete"
                        scope=format!("Deletes {} from {bot_name} on {machine}.", bots::fact_identity(&fact.text))
                        consequences=vec![format!("What new conversations with {bot_name} know of it.")]
                        irreversible="To undo, add it again under Memory, or tell the bot in chat."
                        confirm=Callback::new(move |()| {
                            deleting.set(None);
                            run.run(CommandBody::DeleteBotFact { bot_id: bot_id.clone(), fact_id: id.clone() });
                        })
                        close=Callback::new(move |()| deleting.set(None))
                    />
                }
            })
        }
    };
    let clear_confirm = {
        let (bot_id, bot_name, machine) = (bot_id.clone(), bot_name.clone(), machine.clone());
        move || {
            clearing.get().then(|| {
                let bot_id = bot_id.clone();
                view! {
                    <Confirm
                        title=format!("Delete {bot_name}’s memory?")
                        verb="Delete"
                        scope=format!("Deletes the memory of {bot_name} from {machine}.")
                        consequences=vec![bots::clearing(count())]
                        irreversible=bots::CLEARING_LOSS
                        confirm=Callback::new(move |()| {
                            clearing.set(false);
                            run.run(CommandBody::ClearBotMemory { bot_id: bot_id.clone() });
                        })
                        close=Callback::new(move |()| clearing.set(false))
                    />
                }
            })
        }
    };
    view! {
        <Sheet
            title=Signal::stored("Instructions & memory".to_owned())
            close=close
            kind="bot-knowledge"
        >
            <p class="secondary-text">{format!("{bot_name} on {machine}")}</p>
            <section class="group">
                <h2 class="group-title">"Instructions"</h2>
                <textarea
                    class="instructions"
                    name="instructions"
                    rows="6"
                    aria-label="Instructions"
                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))
                ></textarea>
                <div class="field-foot">
                    <p class="caption" class:error=move || problem().is_some() class:secondary-text=move || problem().is_none()>
                        {move || problem().unwrap_or_else(|| {
                            "Markdown. Every new session the bot starts is told these first.".to_owned()
                        })}
                    </p>
                    <Show when=changed>
                        <button class="secondary small" on:click=move |_| text.set(saved.get_untracked())>
                            "Revert"
                        </button>
                        <button
                            class="primary small"
                            data-action="save-instructions"
                            disabled=move || problem().is_some()
                            on:click=save.clone()
                        >
                            "Save"
                        </button>
                    </Show>
                </div>
            </section>
            <section class="group">
                <h2 class="group-title">{title}</h2>
                <div class="list memory">
                    {list}
                    <Show when=move || matches!(facts.get(), Some(Ok(_)))>
                        <form class="list-row add-fact" on:submit=add.clone()>
                            <input
                                name="fact"
                                placeholder="Add a fact, such as who leads a team"
                                aria-label="Add a fact"
                                autocomplete="off"
                                prop:value=move || adding.get()
                                on:input=move |ev| adding.set(event_target_value(&ev))
                            />
                            <button class="secondary" type="submit" data-action="add-fact">"Add"</button>
                        </form>
                    </Show>
                </div>
                {move || error.get().map(|why| view! { <p class="error" role="alert">{why}</p> })}
            </section>
            <p class="footnote">"People can also tell the bot to remember or forget things in chat."</p>
            <div class="actions">
                <button
                    class="destructive"
                    data-action="clear-memory"
                    disabled=move || count() == 0
                    on:click=move |_| clearing.set(true)
                >
                    "Clear memory…"
                </button>
                <button class="primary" data-action="done" on:click=move |_| close.run(())>"Done"</button>
            </div>
        </Sheet>
        {delete_confirm}
        {clear_confirm}
    }
}

/// A fact: its text and where it was learned, with its thread, Edit and Delete; or, while
/// edited, a field.
#[component]
fn FactRow(
    fact: BotFact,
    now: herder_protocol::Timestamp,
    bot_id: BotId,
    editing: RwSignal<Option<FactId>>,
    deleting: RwSignal<Option<BotFact>>,
    run: Callback<CommandBody>,
) -> impl IntoView {
    let id = fact.id.clone();
    if editing.get_untracked().as_ref() == Some(&id) {
        let text = RwSignal::new(fact.text.clone());
        let save = move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            run.run(CommandBody::SetBotFact {
                bot_id: bot_id.clone(),
                fact_id: Some(id.clone()),
                text: text.get_untracked().trim().to_owned(),
            });
        };
        return view! {
            <form class="list-row add-fact" data-fact=fact.id.to_string() on:submit=save>
                <input
                    name="fact-text"
                    aria-label="Fact"
                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))
                />
                <button class="secondary small" type="button" on:click=move |_| editing.set(None)>"Cancel"</button>
                <button class="primary small" type="submit" data-action="save-fact">"Save"</button>
            </form>
        }
        .into_any();
    }
    let thread = fact.thread.as_ref().and_then(|t| t.url.clone());
    let learned = bots::learned(&fact, now);
    let edit_id = fact.id.clone();
    let deleted = fact.clone();
    view! {
        <div class="list-row" data-fact=fact.id.to_string()>
            <span class="list-row-text">
                <span class="list-row-title">{fact.text.clone()}</span>
                <span class="list-row-detail">{learned}</span>
            </span>
            {thread.map(|url| view! {
                <a class="link small" href=url target="_blank" rel="noopener noreferrer">"Open thread"</a>
            })}
            <button class="secondary small" data-action="edit-fact" on:click=move |_| editing.set(Some(edit_id.clone()))>
                "Edit"
            </button>
            <button class="destructive small" data-action="delete-fact" on:click=move |_| deleting.set(Some(deleted.clone()))>
                "Delete"
            </button>
        </div>
    }
    .into_any()
}

/// The bots' conversations: each bot's sessions, newest first, with who wrote and where; the
/// archived ones on request.
// screen: bot-sessions
#[component]
pub fn BotSessions(
    machines: RwSignal<Vec<herder_client_core::Machine>>,
    open: Callback<Opened>,
) -> impl IntoView {
    let groups = Memo::new(move |_| machines.with(|m| bots::bot_groups(m)));
    let archived = RwSignal::new(false);
    let names = move |host_id: &HostId| {
        machines.with(|m| {
            m.iter()
                .find(|m| &m.host_id == host_id)
                .map(|m| m.name.clone())
                .or_else(|| {
                    m.iter()
                        .flat_map(|m| &m.hosts)
                        .find(|h| &h.host_id == host_id)
                        .map(|h| h.host_name.clone())
                })
                .unwrap_or_else(|| host_id.to_string())
        })
    };
    let sections = move || {
        let all = groups.get();
        if all
            .iter()
            .all(|g| g.live.is_empty() && g.archived.is_empty())
        {
            return view! {
                <div class="empty-state">
                    <h2>"No bot conversations yet"</h2>
                    <p class="secondary-text">
                        "When someone messages one of your bots, the conversation shows up here."
                    </p>
                </div>
            }
            .into_any();
        }
        let live = all
            .iter()
            .filter(|g| !g.live.is_empty())
            .map(|group| {
                let machine = names(&group.host_id);
                let rows = group
                    .live
                    .iter()
                    .map(|(row, origin)| {
                        view! { <TaskRow row=row.clone() machine=format!("{origin} · {machine}") open=open /> }
                    })
                    .collect_view();
                view! {
                    <section class="board-section" data-bot=group.bot_id.to_string()>
                        <h2 class="section-heading">
                            {format!("{} · {}", group.bot_id, kind_label(group.kind))}
                            <span class="count">{group.live.len()}</span>
                        </h2>
                        <ul class="sessions card">{rows}</ul>
                    </section>
                }
            })
            .collect_view();
        let old: Vec<_> = all
            .iter()
            .flat_map(|g| {
                let machine = names(&g.host_id);
                g.archived
                    .iter()
                    .map(move |(row, origin)| (row.clone(), format!("{origin} · {machine}")))
            })
            .collect();
        let count = old.len();
        let old = (count > 0).then(|| {
            let rows = move || {
                archived.get().then(|| {
                    old.iter()
                        .map(|(row, line)| view! { <TaskRow row=row.clone() machine=line.clone() open=open /> })
                        .collect_view()
                })
            };
            view! {
                <section class="board-section">
                    <button class="link" data-action="show-archived" on:click=move |_| archived.update(|a| *a = !*a)>
                        {move || if archived.get() { format!("Hide archived ({count})") } else { format!("Show archived ({count})") }}
                    </button>
                    <ul class="sessions card">{rows}</ul>
                </section>
            }
        });
        view! { {live} {old} }.into_any()
    };
    view! { <div class="bot-sessions">{sections}</div> }
}
