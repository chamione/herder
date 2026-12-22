//! Approving your other devices from the web app: a terminal's `herder login` code, a fresh
//! machine's `herder://own` link, a browser signing in to a hub's web hostname, and what a
//! device of yours without a passkey asks a machine to do. Each is signed with your passkey,
//! as the Mac's approval sheets are. A browser has no nearby discovery: it approves by link or
//! code.

use std::str::FromStr;

use herder_client_core::{ConnectionState, FleetMachine, LoginUri, OwnUri};
use herder_protocol::{ApprovalRequest, HostId, Timestamp};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::fleet_people::{self, BrowserRequest};
use crate::people;
use crate::sheet::{Callout, Sheet, Working};
use crate::sign_in;

/// What an approval approves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// A fresh machine that wants you as its owner, from its `herder://own` link.
    Machine { uri: OwnUri, name: String },
    /// A terminal signing in as you with `herder login`, on a machine this browser has.
    Login {
        host: HostId,
        machine: String,
        code: String,
        fingerprint: String,
        about: String,
    },
    /// A browser signing in to a hub's web hostname.
    Browser(BrowserRequest),
}

impl Request {
    fn code(&self) -> String {
        match self {
            Self::Machine { uri, .. } => uri.code.clone(),
            Self::Login { code, .. } => code.clone(),
            Self::Browser(browser) => browser.code.clone(),
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Machine { name, .. } => format!("Make {name} yours?"),
            Self::Login { machine, .. } => format!("Sign in a terminal on {machine} as you?"),
            Self::Browser(b) => format!("Sign in a browser on {} as you?", b.hostname),
        }
    }

    fn consequence(&self) -> String {
        match self {
            Self::Machine { .. } => {
                "You become its owner. Nobody else gets access unless you add them.".to_owned()
            }
            Self::Login { .. } => "The terminal gets its own sign-in under your name, listed with \
                                   your devices. Your passkey stays with you."
                .to_owned(),
            Self::Browser(b) => format!(
                "The browser can use herder on {} as you for 30 days. Your passkey stays with you.",
                b.hostname
            ),
        }
    }

    /// The fact under the code: where the machine is, or who asks.
    fn about(&self) -> (&'static str, String) {
        match self {
            Self::Machine { uri, .. } => {
                ("Address", uri.hosts.first().cloned().unwrap_or_default())
            }
            Self::Login { about, .. } => ("From", about.clone()),
            Self::Browser(b) => ("Browser", b.client.clone()),
        }
    }

    fn fingerprint(&self) -> String {
        match self {
            Self::Machine { uri, .. } => uri.fingerprint.clone(),
            Self::Login { fingerprint, .. } => fingerprint.clone(),
            Self::Browser(_) => String::new(),
        }
    }

    fn done(&self) -> (String, &'static str) {
        match self {
            Self::Machine { name, .. } => (
                format!("{name} is yours"),
                "Your devices can use it now, no code needed.",
            ),
            Self::Login { machine, .. } => (
                format!("The terminal on {machine} is signed in"),
                "Sign it out from your devices in You.",
            ),
            Self::Browser(b) => (
                format!("The browser is signed in to {}", b.hostname),
                "It stays signed in for 30 days, or until it signs out.",
            ),
        }
    }
}

/// Where an approval stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stand {
    Asking,
    Signing,
    Approved,
    Failed(String),
}

/// Approving a new machine, or a terminal's or a browser's sign-in: the question with what
/// approving does under it, the code to compare with the terminal's and the facts, then Not me
/// and Approve with your passkey; once approved, what comes next.
// screen: approve
#[component]
pub fn ApprovalCard(ctx: Ctx, request: Request, done: Callback<()>) -> impl IntoView {
    let stand = RwSignal::new(Stand::Asking);
    let asked = request.clone();
    let approve = move |_| {
        if stand.get_untracked() == Stand::Signing {
            return;
        }
        stand.set(Stand::Signing);
        let (ctx, request) = (ctx.clone(), asked.clone());
        spawn_local(async move {
            let approved = match &request {
                Request::Machine { uri, .. } => {
                    let target = FleetMachine::at(uri.hosts.clone(), uri.fingerprint.clone());
                    let me = sign_in::known_me(&ctx).await;
                    sign_in::claim(&ctx, target, uri.code.clone(), String::new(), me).await
                }
                Request::Login { host, code, .. } => {
                    fleet_people::approve_login(&ctx, host, code).await
                }
                Request::Browser(browser) => fleet_people::approve_browser(&ctx, browser).await,
            };
            stand.try_set(match approved {
                Ok(()) => Stand::Approved,
                Err(err) => Stand::Failed(err),
            });
        });
    };
    let not_mine = if matches!(request, Request::Machine { .. }) {
        "Not mine"
    } else {
        "Not me"
    };
    let what = if matches!(request, Request::Browser(_)) {
        "browser"
    } else {
        "terminal"
    };
    let (about_label, about) = request.about();
    let fingerprint = request.fingerprint();
    let (done_title, done_detail) = request.done();
    let asking = view! {
        <div class="approval">
            <h2>{request.title()}</h2>
            <p class="secondary-text">{request.consequence()}</p>
            <dl class="facts">
                <dt>"Code"</dt>
                <dd class="code-halves" data-code=request.code()>{people::halves(&request.code())}</dd>
                {(!about.is_empty()).then(|| view! { <dt>{about_label}</dt><dd>{about}</dd> })}
                {(!fingerprint.is_empty())
                    .then(|| view! { <dt>"Fingerprint"</dt><dd class="mono">{people::short_fingerprint(&fingerprint)}</dd> })}
            </dl>
            <p class="footnote">{format!("Check that the {what} shows the same code.")}</p>
            {move || match stand.get() {
                Stand::Failed(why) => Some(view! { <Callout tone="danger" title="Couldn't approve" message=why /> }),
                _ => None,
            }}
            <div class="actions end">
                <button
                    class="secondary"
                    data-action="decline"
                    disabled=move || stand.get() == Stand::Signing
                    on:click=move |_| done.run(())
                >
                    {not_mine}
                </button>
                <button
                    class="primary"
                    data-action="approve-request"
                    disabled=move || stand.get() == Stand::Signing
                    on:click=approve
                >
                    {move || if stand.get() == Stand::Signing { "Approving…" } else { "Approve with your passkey" }}
                </button>
            </div>
        </div>
    }
    .into_any();
    let approved = view! {
        <div class="approval done" role="status">
            <span class="done-mark" aria-hidden="true">"✓"</span>
            <h2>{done_title}</h2>
            <p class="secondary-text">{done_detail}</p>
            <div class="actions end">
                <button class="primary" data-action="done" on:click=move |_| done.run(())>"Done"</button>
            </div>
        </div>
    }
    .into_any();
    view! {
        <div class:hidden=move || stand.get() == Stand::Approved>{asking}</div>
        <div class:hidden=move || stand.get() != Stand::Approved>{approved}</div>
    }
}

/// Approve from a link: paste the `herder://login`, `herder://own` or `herder://browser` link
/// another device shows, or type a terminal's code and pick its machine; the approval follows.
// screen: approve-link
#[component]
pub fn ApprovePage(ctx: Ctx) -> impl IntoView {
    let text = RwSignal::new(String::new());
    let machine = RwSignal::new(None::<HostId>);
    let request = RwSignal::new(None::<Request>);
    let problem = RwSignal::new(None::<String>);
    let browser = RwSignal::new(None::<(String, Option<String>)>);
    let machines = ctx.machines;
    let choices = Memo::new(move |_| {
        machines.with(|ms| {
            ms.iter()
                .filter(|m| m.connection == ConnectionState::Connected)
                .map(|m| (m.host_id.clone(), m.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    let read = move |_| {
        problem.set(None);
        let pasted = text.get_untracked().trim().to_owned();
        if pasted.is_empty() {
            problem.set(Some("Paste a herder link, or type the code.".to_owned()));
            return;
        }
        if let Some((host, code)) = people::browser_link(&pasted) {
            browser.set(Some((code, Some(host))));
            return;
        }
        let known = |fingerprint: &str| {
            machines.with_untracked(|ms| {
                ms.iter()
                    .find(|m| m.fingerprint.eq_ignore_ascii_case(fingerprint))
                    .map(|m| (m.host_id.clone(), m.name.clone()))
            })
        };
        let read = if pasted.starts_with("herder://login") {
            LoginUri::from_str(&pasted)
                .map_err(|e| e.to_string())
                .and_then(|uri| {
                    let (host, name) = known(&uri.fingerprint).ok_or_else(|| {
                        "This browser isn't signed in to that machine: add it first.".to_owned()
                    })?;
                    Ok(Request::Login {
                        host,
                        machine: name,
                        code: uri.code,
                        fingerprint: uri.fingerprint,
                        about: "herder login".to_owned(),
                    })
                })
        } else if pasted.starts_with("herder://own") {
            OwnUri::from_str(&pasted)
                .map_err(|e| e.to_string())
                .map(|uri| Request::Machine {
                    name: uri
                        .name
                        .clone()
                        .or_else(|| uri.hosts.first().cloned())
                        .unwrap_or_else(|| "the machine".to_owned()),
                    uri,
                })
        } else if pasted.starts_with("herder://") {
            Err("That link isn't one to approve. Paste it under Add machine instead.".to_owned())
        } else {
            let chosen = machine
                .get_untracked()
                .or_else(|| choices.with_untracked(|c| c.first().map(|(h, _)| h.clone())));
            let name = chosen.as_ref().and_then(|host| {
                choices
                    .with_untracked(|c| c.iter().find(|(h, _)| h == host).map(|(_, n)| n.clone()))
            });
            match (chosen, name) {
                (Some(host), Some(name)) => {
                    let fingerprint = machines.with_untracked(|ms| {
                        ms.iter()
                            .find(|m| m.host_id == host)
                            .map(|m| m.fingerprint.clone())
                            .unwrap_or_default()
                    });
                    Ok(Request::Login {
                        host,
                        machine: name,
                        code: pasted,
                        fingerprint,
                        about: "herder login".to_owned(),
                    })
                }
                _ => Err("No machine of yours is connected.".to_owned()),
            }
        };
        match read {
            Ok(read) => request.set(Some(read)),
            Err(err) => problem.set(Some(err)),
        }
    };
    let options = move || {
        choices
            .get()
            .into_iter()
            .map(|(host, name)| view! { <option value=host.to_string()>{name}</option> })
            .collect_view()
    };
    let card_ctx = ctx.clone();
    let card = move || {
        let shown = request.get()?;
        Some(view! {
            <ApprovalCard
                ctx=card_ctx.clone()
                request=shown
                done=Callback::new(move |()| {
                    request.set(None);
                    text.set(String::new());
                })
            />
        })
    };
    let browser_ctx = ctx.clone();
    let browser_sheet = move || {
        let (code, hostname) = browser.get()?;
        Some(view! {
            <BrowserApproveSheet
                ctx=browser_ctx.clone()
                code=code
                hostname=hostname
                close=Callback::new(move |()| browser.set(None))
            />
        })
    };
    view! {
        <div class="approve-page">
            <Show
                when=move || request.with(Option::is_none)
                fallback=card
            >
                <form class="sub-form" on:submit=|ev| ev.prevent_default()>
                    <h2>"Approve a sign-in"</h2>
                    <p class="secondary-text">
                        "Paste the herder link a terminal or a new machine shows, or type the code \
                         a terminal shows and pick its machine."
                    </p>
                    <label for="approve-paste">"Link or code"</label>
                    <textarea
                        id="approve-paste"
                        rows="2"
                        spellcheck="false"
                        autocomplete="off"
                        placeholder="herder://login?… or K7Q-4PD"
                        prop:value=move || text.get()
                        on:input=move |ev| text.set(event_target_value(&ev))
                    ></textarea>
                    <Show when=move || !text.with(|t| t.trim_start().starts_with("herder://"))>
                        <label for="approve-machine">"On"</label>
                        <select
                            id="approve-machine"
                            on:change=move |ev| machine.set(Some(HostId::new(event_target_value(&ev))))
                        >
                            {options}
                        </select>
                    </Show>
                    {move || problem.get().map(|why| view! { <p class="error" role="alert">{why}</p> })}
                    <div class="actions">
                        <button class="primary" data-action="continue" on:click=read>
                            "Continue"
                        </button>
                    </div>
                </form>
                <button
                    class="link"
                    data-action="approve-browser"
                    on:click=move |_| browser.set(Some((String::new(), None)))
                >
                    "Signing in a browser to your hub? Approve a browser…"
                </button>
            </Show>
        </div>
        {browser_sheet}
    }
}

/// Approving a browser's sign-in to a hub's web hostname: the code it shows, typed here or
/// carried by its `herder://browser` link, is looked up on your hubs; then the approval names
/// the browser and the hostname, and your passkey approves.
// screen: approve-browser
#[component]
pub fn BrowserApproveSheet(
    ctx: Ctx,
    code: String,
    hostname: Option<String>,
    close: Callback<()>,
) -> impl IntoView {
    let typed = RwSignal::new(code.clone());
    let problem = RwSignal::new(None::<String>);
    let looking = RwSignal::new(false);
    let found = RwSignal::new(None::<BrowserRequest>);
    let look_ctx = ctx.clone();
    let look_up = Callback::new(move |()| {
        let code = typed.get_untracked().trim().to_owned();
        if code.is_empty() {
            return;
        }
        problem.set(None);
        looking.set(true);
        let (ctx, hostname) = (look_ctx.clone(), hostname.clone());
        spawn_local(async move {
            let request = fleet_people::browser_request(&ctx, &code, hostname.as_deref()).await;
            looking.try_set(false);
            match request {
                Ok(request) => {
                    found.try_set(Some(request));
                }
                Err(err) => {
                    problem.try_set(Some(err));
                }
            }
        });
    });
    // A link's code is looked up at once.
    if !code.is_empty() {
        look_up.run(());
    }
    let body = move || match found.get() {
        Some(request) => view! {
            <ApprovalCard ctx=ctx.clone() request=Request::Browser(request) done=close />
        }
        .into_any(),
        None => view! {
            <label for="browser-code">"Code"</label>
            <input
                id="browser-code"
                class="mono"
                placeholder="MNPA-QRRW"
                autocomplete="off"
                prop:value=move || typed.get()
                on:input=move |ev| typed.set(event_target_value(&ev))
            />
            {move || problem.get().map(|why| view! { <p class="error" role="alert">{why}</p> })}
            {move || looking.get().then(|| view! { <Working doing="Looking it up…" /> })}
            <div class="sheet-foot">
                <button
                    class="primary"
                    data-action="look-up"
                    disabled=move || typed.with(|t| t.trim().is_empty()) || looking.get()
                    on:click=move |_| look_up.run(())
                >
                    "Continue"
                </button>
            </div>
        }
        .into_any(),
    };
    view! {
        <Sheet title="Approve a browser" subtitle="Enter the code the browser shows." close=close kind="approve-browser">
            {body}
        </Sheet>
    }
}

/// What the device asking is: "the TUI · herder 0.17.0".
fn asker(client: &str) -> String {
    let (name, version) = client.split_once('/').unwrap_or((client, ""));
    let device = match name {
        "herder-tui" => "the TUI",
        "herder-cli" => "the herder CLI",
        other => other,
    };
    if version.is_empty() {
        device.to_owned()
    } else {
        format!("{device} · herder {version}")
    }
}

/// The requests of your devices without a passkey, oldest first, as a sheet over the window:
/// what one asks to do on which machine, who asks, and how long it waits; then Approve with
/// your passkey, or Refuse. Closing it puts that one aside.
// screen: action-request
#[component]
pub fn ActionRequests(ctx: Ctx) -> impl IntoView {
    let machines = ctx.machines;
    let aside = RwSignal::new(Vec::<String>::new());
    let failed = RwSignal::new(None::<String>);
    let signing = RwSignal::new(false);
    let first = Memo::new(move |_| {
        let mut all: Vec<(HostId, String, ApprovalRequest)> = machines.with(|ms| {
            ms.iter()
                .flat_map(|m| {
                    m.approvals
                        .iter()
                        .map(|r| (m.host_id.clone(), m.name.clone(), r.clone()))
                })
                .collect()
        });
        all.sort_by_key(|(_, _, r)| r.expires_at);
        aside.with(|aside| {
            all.into_iter()
                .find(|(_, _, r)| !aside.contains(&r.request_id))
        })
    });
    move || {
        let (host, machine, request) = first.get()?;
        let id = request.request_id.clone();
        let close = {
            let id = id.clone();
            Callback::new(move |()| aside.update(|a| a.push(id.clone())))
        };
        let settle = {
            let ctx = ctx.clone();
            move |approve: bool| {
                let (ctx, host, id) = (ctx.clone(), host.clone(), id.clone());
                signing.set(true);
                failed.set(None);
                spawn_local(async move {
                    let settled = if approve {
                        fleet_people::approve_action(&ctx, &host, &id).await
                    } else {
                        fleet_people::refuse_action(&ctx, &host, &id).await
                    };
                    signing.try_set(false);
                    match settled {
                        // The machine closes the request; until it does, it stays aside.
                        Ok(()) => aside.update(|a| a.push(id)),
                        Err(err) => {
                            failed.try_set(Some(err));
                        }
                    }
                });
            }
        };
        let refuse = settle.clone();
        let expires = request.expires_at;
        let left = move || {
            let seconds = expires.duration_since(Timestamp::now()).as_secs().max(0);
            format!("in {}:{:02}", seconds / 60, seconds % 60)
        };
        let from = asker(&request.client);
        let device = from.split(" · ").next().unwrap_or_default().to_owned();
        Some(view! {
            <Sheet
                title=format!("{} on {machine}?", request.action)
                subtitle=format!("Approving lets {device} do this once, and nothing else.")
                close=close
                kind="action-request"
            >
                <dl class="facts">
                    <dt>"Asked by"</dt>
                    <dd>{from}</dd>
                    <dt>"Expires"</dt>
                    <dd>{left}</dd>
                </dl>
                {move || failed.get().map(|why| view! { <Callout tone="danger" title="Couldn't send your answer" message=why /> })}
                <div class="sheet-foot">
                    <button
                        class="secondary"
                        data-action="refuse"
                        disabled=move || signing.get()
                        on:click=move |_| refuse(false)
                    >
                        "Refuse"
                    </button>
                    <button
                        class="primary"
                        data-action="approve-action"
                        disabled=move || signing.get()
                        on:click=move |_| settle(true)
                    >
                        "Approve with your passkey"
                    </button>
                </div>
            </Sheet>
        })
    }
}
