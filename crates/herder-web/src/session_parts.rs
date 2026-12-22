//! A session's parts around its transcript, as the Mac's: who its agents act for, find, the
//! checkpoint rail, its pull requests, its queue, a message's images, a failed turn's card, and
//! the agents it started with what they reported.

use std::collections::HashSet;

use herder_client_core::ConnectionState;
use herder_protocol::{
    ApprovalDecision, Attachment, CommandBody, CommandResult, ErrorClass, IMAGE_MEDIA_TYPES,
    PromptId, SessionId, SessionStatus,
};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;

use crate::fetch::{self, Fetched};
use crate::inspector::Tab;
use crate::markdown;
use crate::session::{Entry, first_line};
use crate::session_view::Here;
use crate::transcript::{self, Progress, Resolution};

/// Who the session's agents act for, when that person left the machine: a prompt makes them
/// act for whoever sends it.
// screen: acts-for
#[component]
pub fn ActsFor(here: Here) -> impl IntoView {
    let ctx = here.ctx.get_value();
    let via = here.via.get_value();
    let connected = Memo::new({
        let via = via.clone();
        move |_| {
            ctx.machines.with(|machines| {
                machines
                    .iter()
                    .any(|m| m.host_id == via && m.connection == ConnectionState::Connected)
            })
        }
    });
    // The ids of the people on the machine; `None` until it said.
    let people = RwSignal::new(None::<Vec<String>>);
    let client = here.ctx.with_value(|ctx| ctx.client.clone());
    Effect::new(move |_| {
        let who = here.live.acts_for.get();
        if !connected.get() || who.is_none() {
            return;
        }
        let (client, via) = (client.clone(), via.clone());
        spawn_local(async move {
            if let Ok(CommandResult::People { people: listed }) =
                client.send(via, CommandBody::ListPeople).await
            {
                people.set(Some(
                    listed.iter().map(|p| p.person_id.to_string()).collect(),
                ));
            }
        });
    });
    let gone = move || {
        let who = here.live.acts_for.get()?;
        let known =
            people.with(|people| people.as_ref().map(|ids| ids.contains(&who.to_string())))?;
        (!known).then_some(())
    };
    move || {
        gone().map(|()| {
            let machine = here
                .machine
                .with(|m| m.as_ref().map(|m| m.0.clone()))
                .unwrap_or_else(|| "this machine".to_owned());
            view! {
                <p class="acts-for" role="status">
                    {format!(
                        "These agents act for someone who is no longer on {machine}. Send a prompt and they act for you."
                    )}
                </p>
            }
        })
    }
}

/// Find in the transcript: every entry with what is typed, the newest first, stepping back
/// and forth; the entry found scrolls into view.
// screen: find
#[component]
pub fn FindBar(here: Here) -> impl IntoView {
    let (ui, live) = (here.ui, here.live);
    let input = NodeRef::<leptos::html::Input>::new();
    let found = Memo::new(move |_| {
        let query = ui.find.get()?;
        live.len.track();
        let texts: Vec<String> = live
            .session
            .with_value(|session| session.entries.iter().map(transcript::text).collect());
        Some(transcript::matches(&texts, &query))
    });
    // A new query keeps the match it is on when that still matches, else goes to the newest.
    Effect::new(move |_| {
        let Some(matches) = found.get() else {
            ui.found.set(None);
            return;
        };
        let current = ui.found.get_untracked();
        if current.is_none_or(|at| !matches.contains(&at)) {
            let next = transcript::step(None, -1, &matches);
            ui.found.set(next);
            if let Some(at) = next {
                live.reveal(at);
            }
        }
    });
    // Marks every match drawn, and the current one.
    Effect::new(move |_| {
        let matches = found.get().unwrap_or_default();
        let current = ui.found.get();
        live.start.track();
        live.len.track();
        request_animation_frame(move || mark(&matches, current));
    });
    Effect::new(move |_| {
        if ui.find.with(Option::is_some)
            && let Some(input) = input.get()
        {
            let _ = input.focus();
        }
    });
    let step = move |by: isize| {
        let matches = found.get_untracked().unwrap_or_default();
        let next = transcript::step(ui.found.get_untracked(), by, &matches);
        ui.found.set(next);
        if let Some(at) = next {
            live.reveal(at);
        }
    };
    let keydown = move |ev: web_sys::KeyboardEvent| match ev.key().as_str() {
        "Enter" => {
            ev.prevent_default();
            step(if ev.shift_key() { 1 } else { -1 });
        }
        "Escape" => ui.find.set(None),
        _ => {}
    };
    let position = move || {
        let matches = found.get()?;
        let query = ui.find.get()?;
        if query.trim().is_empty() {
            return None;
        }
        Some(
            match ui
                .found
                .get()
                .and_then(|at| matches.iter().position(|&m| m == at))
            {
                Some(n) => format!("{} of {}", n + 1, matches.len()),
                None => "No matches".to_owned(),
            },
        )
    };
    let none = move || found.with(|f| f.as_ref().is_none_or(Vec::is_empty));
    view! {
        <Show when=move || ui.find.with(Option::is_some)>
            <div class="find-bar" role="search">
                <input
                    node_ref=input
                    class="find-field"
                    type="search"
                    placeholder="Find in transcript"
                    aria-label="Find in transcript"
                    prop:value=move || ui.find.get().unwrap_or_default()
                    on:input=move |ev| ui.find.set(Some(event_target_value(&ev)))
                    on:keydown=keydown
                />
                <span class="find-position secondary-text">{position}</span>
                <button class="icon-button" title="Previous match" aria-label="Previous match" prop:disabled=none on:click=move |_| step(-1)>
                    "↑"
                </button>
                <button class="icon-button" title="Next match" aria-label="Next match" prop:disabled=none on:click=move |_| step(1)>
                    "↓"
                </button>
                <button class="link" on:click=move |_| ui.find.set(None)>"Done"</button>
            </div>
        </Show>
    }
}

/// Marks the drawn entries of `matches`, and `current`.
fn mark(matches: &[usize], current: Option<usize>) {
    let document = document();
    if let Ok(marked) = document.query_selector_all(".transcript .find-match") {
        for at in 0..marked.length() {
            if let Some(el) = marked
                .item(at)
                .and_then(|n| n.dyn_into::<web_sys::Element>().ok())
            {
                let _ = el.class_list().remove_2("find-match", "find-current");
            }
        }
    }
    for at in matches {
        let selector = format!(".transcript [data-entry=\"{at}\"]");
        if let Ok(Some(el)) = document.query_selector(&selector) {
            let _ = el.class_list().add_1("find-match");
            if Some(*at) == current {
                let _ = el.class_list().add_1("find-current");
            }
        }
    }
}

/// A tick per message of the person's down the transcript's edge, the one in view marked; a
/// tick shows its message and the reply, and scrolls to it.
// screen: checkpoints
#[component]
pub fn CheckpointRail(here: Here) -> impl IntoView {
    let live = here.live;
    let ticks = Memo::new(move |_| {
        live.len.track();
        live.session
            .with_value(|session| transcript::checkpoints(&session.entries))
    });
    // The checkpoint the top of the view falls under; above them all, the first. A revealed
    // entry sits 48px below the top.
    let current = Memo::new(move |_| {
        here.ui.scroll.track();
        live.start.track();
        let ticks = ticks.get();
        let top = document()
            .query_selector(".transcript")
            .ok()
            .flatten()
            .map(|scroller| scroller.get_bounding_client_rect().top() + 56.0);
        ticks
            .iter()
            .rev()
            .find(|tick| {
                let Some(top) = top else { return false };
                document()
                    .query_selector(&format!(".transcript [data-entry=\"{}\"]", tick.entry))
                    .ok()
                    .flatten()
                    .is_some_and(|el| el.get_bounding_client_rect().top() <= top)
            })
            .or(ticks.first())
            .map(|tick| tick.entry)
    });
    move || {
        let ticks = ticks.get();
        if ticks.len() < 2 {
            return ().into_any();
        }
        let rows = ticks
            .into_iter()
            .map(|tick| {
                let entry = tick.entry;
                let reply = tick.reply.clone().map(|reply| {
                    view! { <span class="checkpoint-reply secondary-text">{reply}</span> }
                });
                view! {
                    <li>
                        <button
                            class="checkpoint"
                            class:current=move || current.get() == Some(entry)
                            data-checkpoint=entry
                            aria-label=tick.prompt.clone()
                            on:click=move |_| live.reveal(entry)
                        >
                            <span class="tick" aria-hidden="true"></span>
                            <span class="checkpoint-card">
                                <span class="checkpoint-prompt">{tick.prompt.clone()}</span>
                                {reply}
                            </span>
                        </button>
                    </li>
                }
            })
            .collect_view();
        view! {
            <nav class="checkpoints" aria-label="Your messages" title="Your messages">
                <ul>{rows}</ul>
            </nav>
        }
        .into_any()
    }
}

/// The session's pull requests above the composer, live ones first: each opens in a new tab,
/// with its state and checks; its menu copies its link or unlinks it.
// screen: pull-requests
#[component]
pub fn PrStrip(here: Here) -> impl IntoView {
    let prs = here.live.prs;
    let menu = RwSignal::new(None::<u64>);
    let confirm = RwSignal::new(None::<u64>);
    let session_id = here.session_id;
    let read_only = move || here.live.status().get() == SessionStatus::Moved;
    move || {
        let prs = transcript::prs_ordered(&prs.get());
        if prs.is_empty() {
            return ().into_any();
        }
        let rows = prs
            .into_iter()
            .map(|pr| {
                let number = pr.number;
                let checks = transcript::pr_checks(&pr)
                    .into_iter()
                    .map(|(mark, word)| {
                        view! {
                            <span class=format!("check {}", mark.class())>
                                <span class="check-mark" aria-hidden="true">{mark.glyph()}</span>
                                <span class="check-word">{word}</span>
                            </span>
                        }
                    })
                    .collect_view();
                let branch = pr
                    .head_branch
                    .clone()
                    .map(|branch| view! { <span class="pr-branch mono">{branch}</span> });
                let url = pr.url.clone();
                let copied = pr.url.clone();
                view! {
                    <li class="pr" data-pr=number>
                        <a class="pr-link" href=url.clone() target="_blank" rel="noopener" title=format!("Open {url} in a new tab")>
                            <span class="pr-title">
                                <span class="pr-number">{format!("#{number}")}</span>
                                " "
                                {pr.title.clone()}
                            </span>
                            <span class="pr-line secondary-text">
                                <span class=format!("pr-state {}", transcript::pr_state(&pr))>{transcript::pr_state(&pr)}</span>
                                {checks}
                                {branch}
                            </span>
                        </a>
                        <div class="menu-anchor">
                            <button
                                class="icon-button"
                                title="More"
                                aria-label="More"
                                on:click=move |_| menu.update(|open| *open = if *open == Some(number) { None } else { Some(number) })
                            >
                                "⋯"
                            </button>
                            <Show when=move || menu.get() == Some(number)>
                                <div class="menu" role="menu">
                                    <a role="menuitem" href=url.clone() target="_blank" rel="noopener" on:click=move |_| menu.set(None)>
                                        "Open in a new tab"
                                    </a>
                                    <button role="menuitem" on:click={
                                        let copied = copied.clone();
                                        move |_| {
                                            fetch::copy(&copied);
                                            menu.set(None);
                                        }
                                    }>
                                        "Copy link"
                                    </button>
                                    <Show when=move || !read_only()>
                                        <button role="menuitem" class="destructive" data-action="unlink" on:click=move |_| {
                                            menu.set(None);
                                            confirm.set(Some(number));
                                        }>
                                            "Unlink…"
                                        </button>
                                    </Show>
                                </div>
                            </Show>
                        </div>
                        <Show when=move || confirm.get() == Some(number)>
                            <div class="confirm" role="alertdialog" aria-label=format!("Unlink pull request #{number}?")>
                                <p>
                                    <strong>{format!("Unlink pull request #{number}?")}</strong>
                                    " herder stops tracking it for the session. The pull request itself is not changed."
                                </p>
                                <div class="confirm-actions">
                                    <button class="secondary" on:click=move |_| confirm.set(None)>"Cancel"</button>
                                    <button class="destructive" data-action="confirm-unlink" on:click=move |_| {
                                        confirm.set(None);
                                        here.send.run(CommandBody::UnlinkPr {
                                            session_id: session_id.get_value(),
                                            number,
                                        });
                                    }>
                                        "Unlink"
                                    </button>
                                </div>
                            </div>
                        </Show>
                    </li>
                }
            })
            .collect_view();
        view! { <ul class="pr-strip" aria-label="Pull requests">{rows}</ul> }.into_any()
    }
}

/// Links a pull request to the session by its number or its link.
#[component]
pub fn LinkPrDialog(here: Here) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let open = here.ui.link_pr;
    let number = move || text.with(|text| transcript::pr_number(text));
    let client = here.ctx.with_value(|ctx| ctx.client.clone());
    let link = Callback::new(move |()| {
        let Some(number) = number() else { return };
        let command = CommandBody::LinkPr {
            session_id: here.session_id.get_value(),
            number,
        };
        let (client, via) = (client.clone(), here.via.get_value());
        spawn_local(async move {
            match client.send(via, command).await {
                Ok(_) => {
                    text.set(String::new());
                    error.set(None);
                    open.set(false);
                }
                Err(err) => error.set(Some(err.to_string())),
            }
        });
    });
    let title = move || here.live.session.with_value(|session| session.title());
    view! {
        <Show when=move || open.get()>
            <div class="sheet-backdrop" on:click=move |_| open.set(false)></div>
            <div class="dialog" role="dialog" aria-label="Link a pull request">
                <h2>"Link a pull request"</h2>
                <p class="secondary-text">
                    {move || format!("To {}, by its number in the session's repository or by its link.", title())}
                </p>
                <input
                    class="field"
                    id="link-pr"
                    placeholder="123, #123 or a link"
                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))
                    on:keydown=move |ev: web_sys::KeyboardEvent| if ev.key() == "Enter" { link.run(()) }
                />
                {move || error.get().map(|e| view! { <p class="error">{e}</p> })}
                <div class="dialog-actions">
                    <button class="secondary" on:click=move |_| open.set(false)>"Cancel"</button>
                    <button class="primary" data-action="link" prop:disabled=move || number().is_none() on:click=move |_| link.run(())>
                        "Link"
                    </button>
                </div>
            </div>
        </Show>
    }
}

/// The messages waiting for the turn to end, in order: each sends now, moves, or goes; the
/// person's own merge into one.
// screen: queue-tray
#[component]
pub fn QueueTray(here: Here) -> impl IntoView {
    let own = here.own();
    let queue = Memo::new(move |_| {
        own.with(|own| own.as_ref().map(|o| o.queue.clone()).unwrap_or_default())
    });
    let running = here.live.running();
    let session_id = here.session_id;
    let send = here.send;
    move || {
        let queue = queue.get();
        if queue.is_empty() {
            return ().into_any();
        }
        let ids: Vec<PromptId> = queue.iter().map(|q| q.prompt_id.clone()).collect();
        let mergeable = transcript::mergeable(&queue);
        let merge = (!mergeable.is_empty()).then(|| {
            let ids = mergeable.clone();
            view! {
                <button
                    class="link"
                    title="Merge your queued messages into one, so they run as one turn"
                    data-action="merge-queued"
                    on:click=move |_| send.run(CommandBody::MergeQueued {
                        session_id: session_id.get_value(),
                        prompt_ids: ids.clone(),
                    })
                >
                    "Merge into one"
                </button>
            }
        });
        let count = queue.len();
        let heads = here.heads.get();
        let rows = queue
            .into_iter()
            .enumerate()
            .map(|(at, queued)| {
                let id = queued.prompt_id.clone();
                let sender = queued.agent_message.as_ref().map(|message| {
                    view! {
                        <span class="queued-sender secondary-text" title="Sent by another agent">
                            {transcript::sender(&heads, &message.sender_session_id)}
                        </span>
                    }
                });
                let mut extras = Vec::new();
                if queued.images > 0 {
                    extras.push(if queued.images == 1 { "1 image".to_owned() } else { format!("{} images", queued.images) });
                }
                if queued.files > 0 {
                    extras.push(if queued.files == 1 { "1 file".to_owned() } else { format!("{} files", queued.files) });
                }
                let command = move |make: fn(SessionId, PromptId) -> CommandBody| {
                    let id = id.clone();
                    move |_| send.run(make(session_id.get_value(), id.clone()))
                };
                let mover = |to: Option<usize>, label: &'static str, glyph: &'static str| {
                    let target = to.and_then(|to| transcript::moved(at, to, &ids));
                    target.map(|(prompt_id, before)| {
                        view! {
                            <button
                                class="icon-button"
                                title=label
                                aria-label=label
                                on:click=move |_| send.run(CommandBody::MoveQueued {
                                    session_id: session_id.get_value(),
                                    prompt_id: prompt_id.clone(),
                                    before: before.clone(),
                                })
                            >
                                {glyph}
                            </button>
                        }
                    })
                };
                let up = mover(at.checked_sub(1), "Move up", "↑");
                let down = mover(Some(at + 2), "Move down", "↓");
                view! {
                    <li class="queued" data-prompt=queued.prompt_id.to_string()>
                        <span class="queued-text">
                            {sender}
                            <span class="queued-line">{first_line(&queued.text).to_owned()}</span>
                            {(!extras.is_empty()).then(|| view! { <span class="queued-extras secondary-text">{extras.join(" · ")}</span> })}
                        </span>
                        <span class="queued-actions">
                            {up}
                            {down}
                            <button
                                class="link"
                                title="Stop the running turn and run this message next"
                                data-action="send-now"
                                on:click=command(|session_id, prompt_id| CommandBody::SendQueuedNow { session_id, prompt_id })
                            >
                                "Send now"
                            </button>
                            <button
                                class="icon-button"
                                title="Remove from queue"
                                aria-label="Remove from queue"
                                data-action="remove-queued"
                                on:click=command(|session_id, prompt_id| CommandBody::RemoveQueued { session_id, prompt_id })
                            >
                                "×"
                            </button>
                        </span>
                    </li>
                }
            })
            .collect_view();
        view! {
            <section class="queue-tray" aria-label="Queued messages">
                <header class="queue-head">
                    <span class="queue-title">{if running.get() { "Runs after this turn" } else { "Queued" }}</span>
                    <span class="badge">{count}</span>
                    <span class="spacer"></span>
                    {merge}
                </header>
                <ul class="queued-list">{rows}</ul>
            </section>
        }
        .into_any()
    }
}

/// A message's images as thumbnails, each opening full size; its other files by name.
// screen: message-images
#[component]
pub fn MessageImages(here: Here, attachments: Vec<Attachment>) -> impl IntoView {
    let (images, files): (Vec<Attachment>, Vec<Attachment>) = attachments
        .into_iter()
        .partition(|a| a.name.is_none() || IMAGE_MEDIA_TYPES.contains(&a.media_type.as_str()));
    let thumbs = images
        .into_iter()
        .map(|image| {
            let fetched = here.files.get(&image.attachment_id);
            let size = image.size;
            move || match fetched.get() {
                Fetched::Loading => {
                    view! { <span class="thumb loading" aria-label="Loading the image"></span> }
                        .into_any()
                }
                Fetched::Ready { url, .. } => {
                    let shown = url.clone();
                    view! {
                        <button
                            class="thumb"
                            title="Open full size"
                            on:click=move |_| here.ui.image.set(Some((shown.clone(), size)))
                        >
                            <img src=url alt="An image of the message" />
                        </button>
                    }
                    .into_any()
                }
                Fetched::Missing(why) => view! {
                    <span class="thumb missing" title=why>"Image not available"</span>
                }
                .into_any(),
            }
        })
        .collect_view();
    let files = files
        .into_iter()
        .map(|file| {
            let name = file.name.clone().unwrap_or_else(|| "file".to_owned());
            let tip = name.clone();
            view! {
                <span class="file-chip" title=tip>
                    <span aria-hidden="true">"▤ "</span>
                    {name}
                    <span class="secondary-text">{format!(" · {}", transcript::size(file.size))}</span>
                </span>
            }
        })
        .collect_view();
    view! {
        <div class="message-images">{thumbs}</div>
        <div class="message-files">{files}</div>
    }
}

/// An image full size, fit to the window and never enlarged.
#[component]
pub fn ImageViewer(here: Here) -> impl IntoView {
    let shown = here.ui.image;
    let dims = RwSignal::new(None::<(u32, u32)>);
    let close = move || {
        shown.set(None);
        dims.set(None);
    };
    move || {
        shown.get().map(|(url, size)| {
            let subtitle = move || match dims.get() {
                Some((w, h)) => format!("{w} × {h} · {}", transcript::size(size)),
                None => transcript::size(size),
            };
            view! {
                <div class="sheet-backdrop" on:click=move |_| close()></div>
                <div class="viewer image-viewer" role="dialog" aria-label="Image">
                    <header class="viewer-head">
                        <div>
                            <h2>"Image"</h2>
                            <p class="secondary-text">{subtitle}</p>
                        </div>
                        <button class="icon-button" aria-label="Close" title="Close" on:click=move |_| close()>"×"</button>
                    </header>
                    <div class="viewer-body">
                        <img
                            src=url
                            alt="The image, full size"
                            on:load=move |ev| {
                                if let Some(img) = ev.target().and_then(|t| t.dyn_into::<web_sys::HtmlImageElement>().ok()) {
                                    dims.set(Some((img.natural_width(), img.natural_height())));
                                }
                            }
                        />
                    </div>
                </div>
            }
        })
    }
}

/// A failed turn: while it stands, a card saying what happened and what the person can do;
/// once resolved or closed, a quiet line.
// screen: failure-card
#[component]
pub fn FailureCard(here: Here, at: usize) -> impl IntoView {
    let live = here.live;
    let details = RwSignal::new(false);
    move || {
        live.len.track();
        let Some(failure) = live
            .session
            .with_value(|session| transcript::failure(&session.entries, at))
        else {
            return ().into_any();
        };
        let status = live.status().get();
        let retry_at = live.retry_at().get();
        let dismissed = here.ui.dismissed.with(|d| d.contains(&at));
        let waiting = here.ui.waiting.with(|w| w.contains(&at));
        let standing = failure.resolution == Resolution::Standing;
        if standing
            && waiting
            && let Some(retry) = retry_at
        {
            return view! {
                <div class="entry notice" data-entry=at>
                    {format!("Usage limit reached · sends when it resets at {}", fetch::time(retry))}
                </div>
            }
            .into_any();
        }
        if !standing || dismissed || status == SessionStatus::Archived {
            return view! {
                <div class="entry notice" class:attention=standing data-entry=at>{failure.line()}</div>
            }
            .into_any();
        }
        let (provider, account_id) = live.account().get();
        let (machine, accounts) = here.machine.get().unwrap_or_default();
        let account = accounts
            .iter()
            .find(|a| Some(&a.account_id) == account_id.as_ref())
            .map(|a| a.label.clone())
            .or_else(|| account_id.as_ref().map(ToString::to_string))
            .unwrap_or_else(|| "its".to_owned());
        let provider_name = provider
            .as_ref()
            .and_then(|p| herder_client_core::catalog_entry(p).map(|e| e.display_name.to_owned()))
            .or_else(|| provider.as_ref().map(|p| p.as_str().to_owned()))
            .unwrap_or_else(|| "The provider".to_owned());
        let other = provider
            .as_ref()
            .and_then(|p| transcript::alternative(&accounts, p, account_id.as_ref()))
            .cloned();
        let or_other = |lead: &str| match &other {
            Some(other) => format!("{lead} continue on {} now.", other.label),
            None => String::new(),
        };
        let resets = transcript::failure_summary(failure.class, &failure.message);
        let can_wait = failure.class == ErrorClass::LimitReached
            && status == SessionStatus::WaitingForCapacity
            && retry_at.is_some();
        let (title, message, red) = match failure.class {
            ErrorClass::Auth => (
                format!("{provider_name} signed out the {account} account on {machine}"),
                format!(
                    "Messages you send now wait until the account works again.{} Ask the machine’s owner to sign it in again.",
                    if other.is_some() {
                        format!(" {}", or_other("Or"))
                    } else {
                        String::new()
                    }
                ),
                false,
            ),
            ErrorClass::LimitReached => {
                let message = match retry_at.filter(|_| can_wait) {
                    Some(retry) => format!(
                        "It resets at {}. Your message sends then{}",
                        fetch::time(retry),
                        match &other {
                            Some(other) => format!(", or continue on {} now.", other.label),
                            None => ".".to_owned(),
                        }
                    ),
                    None => {
                        let when = resets
                            .split_once(" · ")
                            .map(|(_, when)| format!("It {when}."))
                            .unwrap_or_else(|| {
                                "It resets later; the provider did not say when.".to_owned()
                            });
                        if other.is_some() {
                            format!("{when} {}", or_other("Or"))
                        } else {
                            when
                        }
                    }
                };
                (
                    format!("{provider_name} usage limit reached on the {account} account"),
                    message,
                    false,
                )
            }
            ErrorClass::Unreachable => (
                format!("The {account} account’s endpoint could not be reached"),
                format!(
                    "Check that the server it points at is running and reachable from {machine}{}",
                    match &other {
                        Some(other) => format!(", or continue on {}.", other.label),
                        None => ".".to_owned(),
                    }
                ),
                true,
            ),
            ErrorClass::Transient => ("The turn failed, for now".to_owned(), resets.clone(), true),
            _ => ("The turn failed".to_owned(), resets.clone(), true),
        };
        let session_id = here.session_id.get_value();
        let retry = failure.prompt.clone().map(|prompt| {
            let session_id = session_id.clone();
            view! {
                <button class=if can_wait { "secondary" } else { "primary" } data-action="retry" on:click=move |_| {
                    here.send.run(CommandBody::SendPrompt {
                        session_id: session_id.clone(),
                        text: prompt.clone(),
                        images: Vec::new(),
                        files: Vec::new(),
                    });
                }>
                    "Retry"
                </button>
            }
        });
        let switch = other.map(|other| {
            let same = provider.as_ref() == Some(&other.provider);
            let (session_id, prompt) = (session_id.clone(), failure.prompt.clone());
            let limit = failure.class == ErrorClass::LimitReached;
            let client = here.ctx.with_value(|ctx| ctx.client.clone());
            view! {
                <button class="secondary" data-action="switch-account" on:click=move |_| {
                    let command = if same {
                        CommandBody::SwitchAccount { session_id: session_id.clone(), account_id: other.account_id.clone() }
                    } else {
                        CommandBody::SwitchProvider { session_id: session_id.clone(), account_id: other.account_id.clone(), model: None }
                    };
                    let resend = limit.then(|| prompt.clone()).flatten().map(|text| CommandBody::SendPrompt {
                        session_id: session_id.clone(),
                        text,
                        images: Vec::new(),
                        files: Vec::new(),
                    });
                    let (client, via, error) = (client.clone(), here.via.get_value(), here.error);
                    spawn_local(async move {
                        if let Err(err) = client.send(via.clone(), command).await {
                            return error.set(Some(err.to_string()));
                        }
                        if let Some(resend) = resend && let Err(err) = client.send(via, resend).await {
                            error.set(Some(err.to_string()));
                        }
                    });
                }>
                    "Switch account"
                </button>
            }
        });
        let wait = can_wait.then(|| view! {
            <button class="primary" data-action="wait" on:click=move |_| here.ui.waiting.update(|w| { w.insert(at); })>
                "Wait"
            </button>
        });
        let count = (failure.count > 1)
            .then(|| view! { <span class="failure-count">{format!("×{}", failure.count)}</span> });
        let raw = failure.message.clone();
        view! {
            <section class="entry failure-card" class:red=red data-entry=at aria-label="Failed turn">
                <header class="failure-head">
                    <span class="failure-icon" aria-hidden="true">{if failure.class == ErrorClass::LimitReached { "⧗" } else { "!" }}</span>
                    <h3>{title}</h3>
                    {count}
                    <button
                        class="icon-button"
                        title="Close; it stays in the transcript as a line"
                        aria-label="Close"
                        on:click=move |_| here.ui.dismissed.update(|d| { d.insert(at); })
                    >
                        "×"
                    </button>
                </header>
                <p class="failure-message">{message}</p>
                <Show when=move || details.get()>
                    <pre class="failure-details mono">{raw.clone()}</pre>
                </Show>
                <div class="failure-actions">
                    {wait}
                    {retry}
                    {switch}
                    <button class="ghost" on:click=move |_| details.update(|d| *d = !*d)>
                        {move || if details.get() { "Hide details" } else { "Details" }}
                    </button>
                </div>
            </section>
        }
        .into_any()
    }
}

/// How the child `id` stands, from its machine's list.
fn progress(here: &Here, id: &SessionId) -> Progress {
    Progress::of(here.head_of(id).as_ref())
}

/// The agents a run of spawns started, in one card: how they stand, counted, and a row for
/// each that opens it.
// screen: children-card
#[component]
pub fn ChildrenCard(here: Here, at: usize) -> impl IntoView {
    let live = here.live;
    move || {
        live.len.track();
        here.heads.track();
        let Some(children) = live
            .session
            .with_value(|session| transcript::children_run(&session.entries, at))
        else {
            return ().into_any();
        };
        let states: Vec<Progress> = children.iter().map(|(id, _)| progress(&here, id)).collect();
        let tint = [Progress::Running, Progress::NeedsYou, Progress::Failed]
            .into_iter()
            .find(|p| states.contains(p))
            .map_or("idle", Progress::class);
        let dots = states
            .iter()
            .take(3)
            .map(|p| view! { <span class=format!("dot {}", p.class()) aria-hidden="true"></span> })
            .collect_view();
        let heading = match children.len() {
            1 => "Started 1 agent".to_owned(),
            n => format!("Started {n} agents"),
        };
        let rows = children
            .into_iter()
            .zip(states.iter().copied())
            .map(|((id, task), state)| {
                let title = here
                    .head_of(&id)
                    .and_then(|head| head.title)
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| task.clone());
                let mut caption = state.label().to_owned();
                if title != task {
                    caption.push_str(&format!(" · {}", first_line(&task)));
                }
                view! {
                    <li>
                        <button
                            class="child-row"
                            data-child=id.to_string()
                            title=format!("Open child session: {title}")
                            on:click=move |_| here.open_session(id.clone())
                        >
                            <span class=format!("dot {}", state.class()) aria-hidden="true"></span>
                            <span class="child-text">
                                <span class="child-title">{title.clone()}</span>
                                <span class="child-caption secondary-text" title=task.clone()>{caption}</span>
                            </span>
                            <span class="chevron" aria-hidden="true">"›"</span>
                        </button>
                    </li>
                }
            })
            .collect_view();
        view! {
            <section class="entry children-card" data-entry=at aria-label=heading.clone()>
                <header class="children-head">
                    <span class="dots">{dots}</span>
                    <h3>{heading.clone()}</h3>
                </header>
                <p class=format!("children-summary {tint}")>{transcript::summary(&states)}</p>
                <ul class="children">{rows}</ul>
            </section>
        }
        .into_any()
    }
}

/// A helper the person's agent started, as a card of its own: how it stands, what it says,
/// and Promote, which makes it a session of its own.
// screen: helper-card
#[component]
pub fn HelperCards(here: Here, at: usize) -> impl IntoView {
    let Some(Entry::Child { session_id, task }) = here
        .live
        .session
        .with_value(|session| session.entries.get(at).cloned())
    else {
        return ().into_any();
    };
    let card = move || {
        let head = here.head_of(&session_id);
        let state = Progress::of(head.as_ref());
        let title = head
            .as_ref()
            .and_then(|head| head.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| task.clone());
        let summary = head.as_ref().and_then(|head| head.summary.clone());
        let (open, promote) = (session_id.clone(), session_id.clone());
        view! {
            <section class="entry helper-card" data-entry=at data-child=session_id.to_string()>
                <header class="children-head">
                    <span class=format!("dot {}", state.class()) aria-hidden="true"></span>
                    <span class="child-text">
                        <span class="child-title">{title}</span>
                        <span class="child-caption secondary-text">{format!("Helper · {}", state.label())}</span>
                    </span>
                </header>
                {summary.map(|s| view! { <p class="helper-summary secondary-text">{s}</p> })}
                <div class="helper-actions">
                    <button class="secondary" on:click=move |_| here.open_session(open.clone())>"Open"</button>
                    <button
                        class="secondary"
                        title="Make it a session of its own, in the session list"
                        on:click=move |_| here.send.run(CommandBody::PromoteSession { session_id: promote.clone() })
                    >
                        "Promote"
                    </button>
                </div>
            </section>
        }
    };
    card.into_any()
}

/// A run of reports from the agents a session started, as one line that opens them in the
/// inspector; a failed agent's latest report stands on its own.
// screen: agents-reported
#[component]
pub fn AgentsReported(here: Here, at: usize) -> impl IntoView {
    let live = here.live;
    move || {
        live.len.track();
        here.heads.track();
        let failed = |id: &SessionId| progress(&here, id) == Progress::Failed;
        let (run, stands) = live.session.with_value(|session| {
            (
                transcript::reports_run(&session.entries, at, failed),
                transcript::report_stands(&session.entries, at, failed),
            )
        });
        if stands {
            let summary = live
                .session
                .with_value(|session| match session.entries.get(at) {
                    Some(Entry::Report { summary, .. }) => first_line(summary).to_owned(),
                    _ => String::new(),
                });
            return view! {
                <div class="entry notice attention" data-entry=at>{format!("↳ report: {summary}")}</div>
            }
            .into_any();
        }
        let Some(children) = run else {
            return ().into_any();
        };
        let names: Vec<String> = children
            .iter()
            .map(|id| {
                here.head_of(id)
                    .and_then(|head| head.title)
                    .unwrap_or_else(|| transcript::sender(&[], id))
            })
            .collect();
        let label = match children.len() {
            1 => "1 agent reported".to_owned(),
            n => format!("{n} agents reported"),
        };
        let last = children.last().cloned();
        view! {
            <button
                class="entry agents-reported"
                data-entry=at
                title=format!("Read the reports of {}", names.join(", "))
                on:click=move |_| {
                    here.ui.agent.set(last.clone());
                    here.ui.inspector.set(Some(Tab::Agents));
                }
            >
                {label}
                <span class="chevron" aria-hidden="true">" ›"</span>
            </button>
        }
        .into_any()
    }
}

/// The agents' reports, for the inspector: each child the session started, how it stands,
/// its latest report and its earlier ones, and Open session.
// screen: agent-reports
#[component]
pub fn AgentReports(here: Here) -> impl IntoView {
    let live = here.live;
    move || {
        live.len.track();
        here.heads.track();
        let (children, entries) = live.session.with_value(|session| {
            (
                transcript::children(&session.entries),
                session.entries.clone(),
            )
        });
        if children.is_empty() {
            return view! { <p class="empty">"This session started no agents."</p> }.into_any();
        }
        let expanded: HashSet<SessionId> = here.ui.agent.get().into_iter().collect();
        children
            .into_iter()
            .map(|(id, task)| {
                let head = here.head_of(&id);
                let state = Progress::of(head.as_ref());
                let title = head
                    .as_ref()
                    .and_then(|head| head.title.clone())
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| task.clone());
                let reports = transcript::reports(&entries, &id);
                let body = match reports.split_first() {
                    Some((latest, earlier)) => {
                        let earlier = earlier
                            .iter()
                            .map(|report| view! {
                                <details class="earlier-report">
                                    <summary>
                                        "Earlier report"
                                        <span class="secondary-text">{format!(" · {}", transcript::preview(report))}</span>
                                    </summary>
                                    <div class="markdown" inner_html=markdown::html(report)></div>
                                </details>
                            })
                            .collect_view();
                        view! {
                            <div class="report markdown" inner_html=markdown::html(latest)></div>
                            {earlier}
                        }
                        .into_any()
                    }
                    None => view! { <p class="secondary-text">"No report yet"</p> }.into_any(),
                };
                let open = id.clone();
                view! {
                    <details class="agent-report" data-child=id.to_string() open=expanded.contains(&id)>
                        <summary>
                            <span class=format!("dot {}", state.class()) aria-hidden="true"></span>
                            <span class="child-text">
                                <span class="child-title">{title}</span>
                                <span class="child-caption secondary-text">{state.label()}</span>
                            </span>
                        </summary>
                        {body}
                        <button class="link open-session" on:click=move |_| here.open_session(open.clone())>
                            "Open session ›"
                        </button>
                    </details>
                }
            })
            .collect_view()
            .into_any()
    }
}

/// Denies the approval `approval_id`.
pub fn deny(here: &Here, approval_id: herder_protocol::ApprovalId) {
    here.send.run(CommandBody::AnswerApproval {
        session_id: here.session_id.get_value(),
        approval_id,
        decision: ApprovalDecision::Deny,
    });
}
