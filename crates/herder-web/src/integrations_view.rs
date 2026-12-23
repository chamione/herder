//! Integrations, for the owners of a machine, as the Mac app's and the Linux app's: one row
//! each for Slack and Telegram, whatever number of bots they have, then the rest of the
//! catalog, coming soon. Slack's and Telegram's rows open their bots, each opening its page;
//! Add bot keeps the bot's tokens on the machine's hub and puts the bot on the machine
//! ([`crate::integrations`]). The logos are the Mac app's files, under their licences
//! (`apple/HerderKit/Sources/HerderKit/Resources/IntegrationLogos/NOTICE.md`).

use std::collections::HashMap;

use herder_client_core::Machine;
use herder_protocol::{
    Bot, BotId, BotKind, CommandBody, CommandResult, HostId, PermissionMode, Provider, SecretValue,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::bots_view::{DetailSheets, Details, Knowledge};
use crate::integrations::{
    self, BotRole, BotSetup, CATALOG, InstalledBot, MachineBots, Summary, bot_machines, kind_label,
    kind_logo, state_action, state_fix, state_label,
};
use crate::sheet::{Confirm, Sheet};

/// Where Integrations is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum At {
    /// The catalog.
    Root,
    /// A chat's bots.
    Bots(BotKind),
    /// A bot's page.
    Bot(HostId, BotId),
}

/// Each machine's bots as it last listed them, and how to ask again: what every page here
/// reads.
#[derive(Clone)]
pub(crate) struct Bots {
    pub(crate) ctx: Ctx,
    by_host: RwSignal<HashMap<HostId, MachineBots>>,
    /// The latest refusal of a change made on a bot's page.
    error: RwSignal<Option<String>>,
}

impl Bots {
    fn get(&self, host_id: &HostId) -> Option<MachineBots> {
        self.by_host.with(|all| all.get(host_id).cloned())
    }

    pub(crate) fn bot(&self, host_id: &HostId, bot_id: &BotId) -> Option<Bot> {
        self.by_host
            .with(|all| all.get(host_id).and_then(|b| b.bot(bot_id)).cloned())
    }

    /// Asks `host_id` for its bots, then how they stand and which hub it is linked to.
    fn ask(&self, host_id: HostId) {
        self.by_host.update(|all| {
            all.entry(host_id.clone()).or_default();
        });
        let this = self.clone();
        spawn_local(async move { this.load(host_id).await });
    }

    /// [`Self::ask`], done once it returns.
    async fn load(&self, host_id: HostId) {
        if self.list(&host_id).await {
            self.details(host_id).await;
        }
    }

    /// Asks `host_id` for its bots; whether it listed them.
    async fn list(&self, host_id: &HostId) -> bool {
        let bots = match send(&self.ctx, host_id, CommandBody::ListBots).await {
            Ok(CommandResult::Bots { bots }) => Ok(bots),
            Ok(other) => Err(format!("The machine answered {other:?}")),
            Err(err) => Err(err),
        };
        let listed = bots.is_ok();
        self.by_host.update(|all| {
            all.entry(host_id.clone()).or_default().bots = Some(bots);
        });
        listed
    }

    /// Asks `host_id`, which listed its bots, how they stand and which hub it is linked to.
    async fn details(&self, host_id: HostId) {
        if let Ok(CommandResult::BotStatus { bots }) =
            send(&self.ctx, &host_id, CommandBody::GetBotStatus).await
        {
            self.by_host.update(|all| {
                all.entry(host_id.clone()).or_default().statuses = bots;
            });
        }
        let hub = match send(&self.ctx, &host_id, CommandBody::GetHubLink).await {
            Ok(CommandResult::HubLink { hub, .. }) => hub,
            _ => None,
        };
        self.by_host.update(|all| {
            all.entry(host_id).or_default().hub = hub;
        });
    }

    /// Applies `change` to the bot as the machine has it, shows it at once, puts it, then
    /// lists the bots again.
    pub(crate) fn change(&self, host_id: &HostId, bot_id: &BotId, change: impl FnOnce(&mut Bot)) {
        let Some(mut bot) = self.bot(host_id, bot_id) else {
            return;
        };
        change(&mut bot);
        self.by_host.update(|all| {
            if let Some(Some(Ok(list))) = all.get_mut(host_id).map(|b| b.bots.as_mut())
                && let Some(at) = list.iter().position(|b| b.bot_id == bot.bot_id)
            {
                list[at] = bot.clone();
            }
        });
        let this = self.clone();
        let host_id = host_id.clone();
        spawn_local(async move {
            let put = CommandBody::PutBot { bot: Box::new(bot) };
            this.error.set(send(&this.ctx, &host_id, put).await.err());
            this.ask(host_id);
        });
    }

    /// The name of the hub `host_id`'s bots are linked to, when it is linked to one: the
    /// paired hub's, else its address.
    fn hub_of(&self, host_id: &HostId) -> Option<String> {
        let hub = self.get(host_id)?.hub?;
        let paired = self.ctx.machines.with(|machines| {
            machines
                .iter()
                .find(|m| m.fingerprint.eq_ignore_ascii_case(&hub.fingerprint))
                .map(|m| m.name.clone())
        });
        Some(paired.unwrap_or(hub.address))
    }
}

/// Sends `command` to `host_id`, with why it failed in words.
pub(crate) async fn send(
    ctx: &Ctx,
    host_id: &HostId,
    command: CommandBody,
) -> Result<CommandResult, String> {
    ctx.client
        .send(host_id.clone(), command)
        .await
        .map_err(|err| err.to_string())
}

/// Integrations: the catalog, a chat's bots, or a bot's page.
// screen: integrations
#[component]
pub fn IntegrationsPage(ctx: Ctx) -> impl IntoView {
    let bots = Bots {
        ctx: ctx.clone(),
        by_host: RwSignal::new(HashMap::new()),
        error: RwSignal::new(None),
    };
    let at = RwSignal::new(At::Root);
    let adding = RwSignal::new(None::<BotKind>);
    let machines = ctx.machines;
    // Each machine whose bots this browser lists, once it is reached.
    let asking = bots.clone();
    Effect::new(move |_| {
        let hosts: Vec<HostId> = machines.with(|machines| {
            bot_machines(machines)
                .into_iter()
                .map(|m| m.host_id.clone())
                .collect()
        });
        for host in hosts {
            if asking
                .by_host
                .with_untracked(|all| !all.contains_key(&host))
            {
                asking.ask(host);
            }
        }
    });
    let page = {
        let bots = bots.clone();
        move || match at.get() {
            At::Root => view! { <Catalog bots=bots.clone() at=at adding=adding /> }.into_any(),
            At::Bots(kind) => {
                view! { <BotList bots=bots.clone() kind=kind at=at adding=adding /> }.into_any()
            }
            At::Bot(host_id, bot_id) => {
                view! { <BotPage bots=bots.clone() host_id=host_id bot_id=bot_id at=at /> }
                    .into_any()
            }
        }
    };
    let sheet = move || {
        adding.get().map(|kind| {
            view! {
                <AddBot
                    bots=bots.clone()
                    kind=kind
                    close=Callback::new(move |()| adding.set(None))
                />
            }
        })
    };
    view! {
        <div class="integrations">{page}</div>
        {sheet}
    }
}

/// The bots of the fleet, as installed integrations, and whether some machine is still
/// asked or failed to list its bots.
fn installed(bots: &Bots, machines: &[Machine]) -> (Vec<InstalledBot>, bool, bool) {
    let all = bots.by_host.get();
    let listed = integrations::installed(machines, &|host| all.get(host).cloned());
    let owned = bot_machines(machines);
    let asking = owned
        .iter()
        .any(|m| all.get(&m.host_id).is_none_or(|b| b.bots.is_none()));
    let failed = owned.iter().any(|m| {
        matches!(
            all.get(&m.host_id).and_then(|b| b.bots.as_ref()),
            Some(Err(_))
        )
    });
    (listed, asking, failed)
}

/// The catalog: Slack and Telegram, then what is coming.
#[component]
fn Catalog(bots: Bots, at: RwSignal<At>, adding: RwSignal<Option<BotKind>>) -> impl IntoView {
    let machines = bots.ctx.machines;
    let chats = CATALOG
        .iter()
        .filter_map(|integration| integration.installs.map(|kind| (integration, kind)))
        .map(|(integration, kind)| {
            let bots = bots.clone();
            let summary = Memo::new(move |_| {
                let (listed, asking, failed) = machines.with(|m| installed(&bots, m));
                Summary::bots(&listed, kind, asking, failed)
            });
            let open = move |_| {
                if summary.with(|s| s.set_up) {
                    adding.set(Some(kind));
                } else {
                    at.set(At::Bots(kind));
                }
            };
            view! {
                <li>
                    <button class="list-row" data-integration=integration.logo on:click=open>
                        <Logo name=Some(integration.logo) />
                        <span class="list-row-text">
                            <span class="list-row-title">{integration.name}</span>
                            <span class="list-row-detail">
                                {move || summary.with(|s| s.tone.map(|tone| {
                                    view! { <span class=format!("dot {}", tone.class()) aria-hidden="true"></span> }
                                }))}
                                {move || summary.with(|s| s.text.clone())}
                            </span>
                        </span>
                        {move || if summary.with(|s| s.set_up) {
                            view! { <span class="pill" data-action="set-up">"Set up"</span> }.into_any()
                        } else {
                            view! { <span class="chevron" aria-hidden="true">"›"</span> }.into_any()
                        }}
                    </button>
                </li>
            }
        })
        .collect_view();
    let soon = CATALOG
        .iter()
        .filter(|integration| integration.installs.is_none())
        .map(|integration| {
            view! {
                <li class="list-row soon">
                    <Logo name=Some(integration.logo) />
                    <span class="list-row-text">
                        <span class="list-row-title">{integration.name}</span>
                    </span>
                    <span class="secondary-text">"Coming soon"</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <p class="lead">
            "Bring herder to where you work. Integrations keep their tokens on your machines and your hub."
        </p>
        <section class="group">
            <h2 class="group-title">"Chats"</h2>
            <ul class="list">{chats}</ul>
        </section>
        <section class="group">
            <h2 class="group-title">"Coming soon"</h2>
            <ul class="list">{soon}</ul>
        </section>
    }
}

/// Slack's or Telegram's bots, with Add bot.
// screen: integration-bots
#[component]
fn BotList(
    bots: Bots,
    kind: BotKind,
    at: RwSignal<At>,
    adding: RwSignal<Option<BotKind>>,
) -> impl IntoView {
    let machines = bots.ctx.machines;
    let rows = move || {
        let (listed, asking, _) = machines.with(|m| installed(&bots, m));
        let listed: Vec<InstalledBot> = listed.into_iter().filter(|b| b.kind == kind).collect();
        if listed.is_empty() {
            let text = if asking {
                "Asking your machines…"
            } else {
                "No bots yet. Add one to drive your machines from the chat."
            };
            return view! { <li class="list-row empty">{text}</li> }.into_any();
        }
        listed
            .into_iter()
            .map(|bot| {
                let detail = bot.detail();
                let state = bot.state.map(state_label);
                let managed = bot.reason.is_none();
                let target = At::Bot(bot.host_id.clone(), bot.bot_id.clone());
                view! {
                    <li>
                        <button
                            class="list-row"
                            data-bot=bot.bot_id.to_string()
                            disabled=!managed
                            on:click=move |_| at.set(target.clone())
                        >
                            <Logo name=kind_logo(kind) />
                            <span class="list-row-text">
                                <span class="list-row-title">{bot.name.clone()}</span>
                                <span class="list-row-detail">{detail}</span>
                            </span>
                            {state.map(|state| view! { <span class="secondary-text">{state}</span> })}
                            {managed.then(|| view! { <span class="chevron" aria-hidden="true">"›"</span> })}
                        </button>
                    </li>
                }
            })
            .collect_view()
            .into_any()
    };
    view! {
        <button class="link back-link" on:click=move |_| at.set(At::Root)>"‹ Integrations"</button>
        <header class="page-head">
            <Logo name=kind_logo(kind) />
            <h2>{kind_label(kind)}</h2>
            <button class="primary" data-action="add-bot" on:click=move |_| adding.set(Some(kind))>
                "Add bot"
            </button>
        </header>
        <ul class="list">{rows}</ul>
    }
}

/// A bot's page, in the settings pattern: what needs fixing, a row per person with their
/// role, what new threads run on, about it, then removing it. On a machine linked to a hub,
/// where every message goes to its sender's personal agent, it says so instead of what new
/// threads run on, which the bot then starts none of. Each change applies as made.
// screen: bot-page
#[component]
fn BotPage(bots: Bots, host_id: HostId, bot_id: BotId, at: RwSignal<At>) -> impl IntoView {
    let removing = RwSignal::new(false);
    // The bot's sheets, kept while the page redraws as the machine lists the bot again.
    let details = Details::new(&bots, &host_id, &bot_id);
    let machines = bots.ctx.machines;
    let page = {
        let bots = bots.clone();
        let (host_id, bot_id) = (host_id.clone(), bot_id.clone());
        move || {
            let machine = machines.with(|m| m.iter().find(|m| m.host_id == host_id).cloned());
            let (Some(machine), Some(bot)) = (machine, bots.bot(&host_id, &bot_id)) else {
                return view! { <p class="empty">"The machine no longer runs this bot."</p> }
                    .into_any();
            };
            let status = bots.get(&host_id).and_then(|b| b.status(&bot_id).cloned());
            let attention = status
                .as_ref()
                .and_then(|status| Some((state_action(status.state)?, state_fix(status.state)?)));
            let hub = bots.hub_of(&host_id);
            let mut facts = vec![
                ("Bot id", bot.bot_id.to_string()),
                ("Machine", machine.name.clone()),
                ("Bot token", bot.token.to_string()),
            ];
            if let Some(app) = &bot.app_token {
                facts.push(("App token", app.to_string()));
            }
            if let Some(error) = status.as_ref().and_then(|s| s.last_error.as_ref()) {
                facts.push(("Last error", error.message.clone()));
            }
            let facts = facts
                .into_iter()
                .map(|(label, value)| {
                    view! {
                        <div class="fact">
                            <dt>{label}</dt>
                            <dd class="mono">{value}</dd>
                        </div>
                    }
                })
                .collect_view();
            let threads = match hub {
                Some(hub) => view! {
                    <section class="group">
                        <h2 class="group-title">"Messages"</h2>
                        <div class="list">
                            <div class="callout">
                                <strong>{integrations::PERSONAL_AGENTS_TITLE}</strong>
                                <p class="secondary-text">{integrations::personal_agents(&hub)}</p>
                            </div>
                        </div>
                    </section>
                }
                .into_any(),
                None => view! { <NewThreads bots=bots.clone() machine=machine.clone() bot=bot.clone() /> }
                    .into_any(),
            };
            view! {
                <div class="list summary">
                    <div class="list-row">
                        <Logo name=kind_logo(bot.kind) />
                        <span class="list-row-text">
                            <span class="list-row-title">{bot.name.clone()}</span>
                            <span class="list-row-detail">
                                {format!(
                                    "{} bot on {} · {}",
                                    kind_label(bot.kind),
                                    machine.name,
                                    integrations::people_count(bot.allow.len()),
                                )}
                            </span>
                        </span>
                        {status.as_ref().map(|s| view! {
                            <span class="secondary-text" data-state="">{state_label(s.state)}</span>
                        })}
                    </div>
                    {attention.map(|(action, fix)| view! {
                        <div class="list-row attention">
                            <span class="glyph warning" aria-hidden="true"></span>
                            <span class="list-row-text">
                                <span class="list-row-title">{action}</span>
                                <span class="list-row-detail">{fix}</span>
                            </span>
                        </div>
                    })}
                    {move || bots.error.get().map(|error| view! {
                        <div class="list-row error" role="alert">{error}</div>
                    })}
                </div>
                <People bots=bots.clone() host_id=host_id.clone() bot=bot.clone() opened=details.person />
                <Knowledge bot=bot.clone() details=details />
                {threads}
                <section class="group">
                    <h2 class="group-title">"About"</h2>
                    <dl class="list facts">{facts}</dl>
                </section>
                <section class="group">
                    <div class="list">
                        <div class="list-row">
                            <span class="list-row-text">
                                <span class="list-row-title">"Remove bot"</span>
                                <span class="list-row-detail">
                                    {format!("The {} app stays installed", kind_label(bot.kind))}
                                </span>
                            </span>
                            <button class="destructive" data-action="remove-bot" on:click=move |_| removing.set(true)>
                                "Remove…"
                            </button>
                        </div>
                    </div>
                </section>
            }
            .into_any()
        }
    };
    let kind = bots
        .bot(&host_id, &bot_id)
        .map_or(BotKind::Unknown, |bot| bot.kind);
    let (sheets_bots, sheets_host, sheets_bot) = (bots.clone(), host_id.clone(), bot_id.clone());
    let confirm = {
        let bots = bots.clone();
        move || {
            if !removing.get() {
                return None;
            }
            let bot = bots.bot(&host_id, &bot_id)?;
            let machine = machines
                .with(|m| {
                    m.iter()
                        .find(|m| m.host_id == host_id)
                        .map(|m| m.name.clone())
                })
                .unwrap_or_else(|| host_id.to_string());
            let (bots, host_id, bot_id) = (bots.clone(), host_id.clone(), bot_id.clone());
            let remove = Callback::new(move |()| {
                removing.set(false);
                let (bots, host_id, bot_id) = (bots.clone(), host_id.clone(), bot_id.clone());
                spawn_local(async move {
                    let command = CommandBody::RemoveBot { bot_id };
                    match send(&bots.ctx, &host_id, command).await {
                        Ok(_) => at.set(At::Root),
                        Err(err) => bots.error.set(Some(err)),
                    }
                    bots.ask(host_id);
                });
            });
            Some(view! {
                <Confirm
                    title=format!("Remove this {} bot?", kind_label(bot.kind))
                    verb="Remove"
                    scope=format!("Removes {} from {machine}.", bot.name)
                    consequences=integrations::bot_removal(&bot)
                    irreversible=integrations::BOT_REMOVAL_LOSS
                    confirm=remove
                    close=Callback::new(move |()| removing.set(false))
                />
            })
        }
    };
    view! {
        <button class="link back-link" on:click=move |_| at.set(At::Bots(kind))>
            {format!("‹ {}", kind_label(kind))}
        </button>
        <div class="bot-page">{page}</div>
        <DetailSheets bots=sheets_bots host_id=sheets_host bot_id=sheets_bot details=details />
        {confirm}
    }
}

/// The bot's people, each with their role, and adding one by their member ID.
#[component]
fn People(
    bots: Bots,
    host_id: HostId,
    bot: Bot,
    opened: RwSignal<Option<String>>,
) -> impl IntoView {
    let member = RwSignal::new(String::new());
    let name = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let warning = if bot.allow.is_empty() {
        Some(view! {
            <div class="list-row empty">"No one yet. The bot answers only the people listed here."</div>
        }
        .into_any())
    } else if !bot.allow.iter().any(|user| user.owner) {
        Some(view! {
            <div class="list-row attention">
                <span class="glyph warning" aria-hidden="true"></span>
                <span class="list-row-text">
                    <span class="list-row-title">"No owner"</span>
                    <span class="list-row-detail">
                        "Anyone driving the bot can rebind its channels and change its memory. Make someone an owner."
                    </span>
                </span>
            </div>
        }
        .into_any())
    } else {
        None
    };
    let rows = bot
        .allow
        .iter()
        .map(|user| {
            let role = BotRole::of(user);
            let mut roles: Vec<BotRole> = BotRole::PRESETS.to_vec();
            if role == BotRole::Custom {
                roles.push(BotRole::Custom);
            }
            let options = roles
                .into_iter()
                .map(|each| {
                    view! { <option value=each.label() selected=each == role>{each.label()}</option> }
                })
                .collect_view();
            let (bots, host_id, bot_id, person) = (
                bots.clone(),
                host_id.clone(),
                bot.bot_id.clone(),
                user.external_user_id.clone(),
            );
            let pick = move |ev| {
                let picked = event_target_value(&ev);
                let Some(role) = BotRole::PRESETS.into_iter().find(|r| r.label() == picked) else {
                    return;
                };
                let person = person.clone();
                bots.change(&host_id, &bot_id, move |bot| {
                    if let Some(user) = bot.allow.iter_mut().find(|u| u.external_user_id == person) {
                        role.apply(user);
                    }
                });
            };
            let label = format!("Role of {}", user.display_name);
            let id = user.external_user_id.clone();
            view! {
                <div class="list-row" data-person=user.external_user_id.clone()>
                    <button class="list-row-text plain" data-action="open-person" on:click=move |_| opened.set(Some(id.clone()))>
                        <span class="list-row-title">{user.display_name.clone()}</span>
                        {(role == BotRole::Custom).then(|| view! {
                            <span class="list-row-detail">{integrations::abilities(user)}</span>
                        })}
                    </button>
                    <select aria-label=label title=integrations::LEGEND on:change=pick>{options}</select>
                </div>
            }
        })
        .collect_view();
    let people = bot.allow.clone();
    let bot_id = bot.bot_id.clone();
    let add = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        match integrations::person(&member.get_untracked(), &name.get_untracked(), &people) {
            Ok(user) => {
                error.set(None);
                member.set(String::new());
                name.set(String::new());
                bots.change(&host_id, &bot_id, |bot| bot.allow.push(user));
            }
            Err(why) => error.set(Some(why)),
        }
    };
    view! {
        <section class="group">
            <h2 class="group-title">"People"</h2>
            <div class="list">
                {warning}
                {rows}
                <form class="list-row add-person" on:submit=add>
                    <input
                        class="mono"
                        name="member"
                        placeholder="Member ID"
                        aria-label="Member ID"
                        prop:value=move || member.get()
                        on:input=move |ev| member.set(event_target_value(&ev))
                    />
                    <input
                        name="person"
                        placeholder="Name"
                        aria-label="Name"
                        prop:value=move || name.get()
                        on:input=move |ev| name.set(event_target_value(&ev))
                    />
                    <button class="secondary" type="submit" data-action="add-person">"Add"</button>
                </form>
                {move || error.get().map(|error| view! { <p class="list-row error">{error}</p> })}
            </div>
            <p class="footnote">"In Slack, open their profile, then ⋯ › Copy member ID."</p>
        </section>
    }
}

/// What a new thread runs on: its project, provider, model and permissions, each "as new
/// sessions pick" when unset.
#[component]
fn NewThreads(bots: Bots, machine: Machine, bot: Bot) -> impl IntoView {
    let defaults = bot.defaults.clone();
    let host_id = machine.host_id.clone();
    let bot_id = bot.bot_id.clone();
    let projects = machine.projects.clone();
    let providers = integrations::bot_providers(&machine, &defaults);
    let models = integrations::bot_models(&defaults);

    let change = {
        let (bots, host_id, bot_id) = (bots.clone(), host_id.clone(), bot_id.clone());
        move |f: Box<dyn FnOnce(&mut Bot)>| bots.change(&host_id, &bot_id, f)
    };

    let project_options = {
        let none = view! { <option value="" selected=defaults.project_id.is_none()>"None, a chat"</option> };
        let rest = projects
            .iter()
            .map(|p| {
                let selected = defaults.project_id.as_ref() == Some(&p.project_id);
                view! { <option value=p.project_id.to_string() selected=selected>{p.name.clone()}</option> }
            })
            .collect_view();
        (none, rest)
    };
    let on_project = {
        let change = change.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            let picked = projects
                .iter()
                .find(|p| p.project_id.as_str() == picked)
                .map(|p| p.project_id.clone());
            change(Box::new(move |bot| bot.defaults.project_id = picked));
        }
    };
    let provider_options = {
        let none =
            view! { <option value="" selected=defaults.provider.is_none()>"Default"</option> };
        let rest = providers
            .iter()
            .map(|p| {
                let selected = defaults.provider.as_ref() == Some(p);
                view! { <option value=p.as_str().to_owned() selected=selected>{integrations::provider_name(p)}</option> }
            })
            .collect_view();
        (none, rest)
    };
    let on_provider = {
        let change = change.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            let picked: Option<Provider> = providers.iter().find(|p| p.as_str() == picked).cloned();
            change(Box::new(move |bot| {
                bot.defaults.provider = picked;
                bot.defaults.account_ids.clear();
                bot.defaults.model = None;
            }));
        }
    };
    let model_options = {
        let none = view! { <option value="" selected=defaults.model.is_none()>"Provider’s default"</option> };
        let rest = models
            .iter()
            .map(|(id, name)| {
                let selected = defaults.model.as_ref() == Some(id);
                view! { <option value=id.clone() selected=selected>{name.clone()}</option> }
            })
            .collect_view();
        (none, rest)
    };
    let on_model = {
        let change = change.clone();
        move |ev| {
            let picked = event_target_value(&ev);
            let picked = (!picked.is_empty()).then_some(picked);
            change(Box::new(move |bot| bot.defaults.model = picked));
        }
    };
    let mode_options = {
        let none = view! { <option value="" selected=defaults.permission_mode.is_none()>"Default"</option> };
        let rest = integrations::MODES
            .iter()
            .map(|mode| {
                let selected = defaults.permission_mode == Some(*mode);
                view! { <option value=integrations::mode_label(*mode) selected=selected>{integrations::mode_label(*mode)}</option> }
            })
            .collect_view();
        (none, rest)
    };
    let on_mode = move |ev| {
        let picked = event_target_value(&ev);
        let picked: Option<PermissionMode> = integrations::MODES
            .into_iter()
            .find(|mode| integrations::mode_label(*mode) == picked);
        change(Box::new(move |bot| bot.defaults.permission_mode = picked));
    };
    let no_provider = defaults.provider.is_none();
    view! {
        <section class="group">
            <h2 class="group-title">"New threads"</h2>
            <div class="list form">
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Project"</span>
                        <span class="list-row-detail">"When the channel has none of its own"</span>
                    </span>
                    <select name="project" on:change=on_project>{project_options}</select>
                </label>
                <label class="list-row field">
                    <span class="list-row-title">"Provider"</span>
                    <select name="provider" on:change=on_provider>{provider_options}</select>
                </label>
                <label class="list-row field">
                    <span class="list-row-title">"Model"</span>
                    <select name="model" disabled=no_provider on:change=on_model>{model_options}</select>
                </label>
                <label class="list-row field">
                    <span class="list-row-text">
                        <span class="list-row-title">"Permissions"</span>
                        <span class="list-row-detail">"What agents may do without asking"</span>
                    </span>
                    <select name="permissions" on:change=on_mode>{mode_options}</select>
                </label>
            </div>
        </section>
    }
}

/// Adding a bot of `kind`: its machine, name and tokens. Saving puts the tokens into the
/// machine's hub as machine-level secrets, in a set of the bot's own granted to the machine
/// for its own use, then the bot on the machine. The browser signs the secrets with the
/// person's passkey.
// screen: add-bot
#[component]
fn AddBot(bots: Bots, kind: BotKind, close: Callback<()>) -> impl IntoView {
    let machines = bots.ctx.machines;
    let targets = Memo::new(move |_| {
        machines.with(|m| {
            bot_machines(m)
                .into_iter()
                .map(|m| (m.host_id.clone(), m.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    let machine = RwSignal::new(String::new());
    let chat = RwSignal::new(kind);
    let name = RwSignal::new(String::new());
    let token = RwSignal::new(String::new());
    let app_token = RwSignal::new(String::new());
    let message = RwSignal::new(None::<(String, bool)>);
    let saving = RwSignal::new(false);
    let picked = move || {
        targets.with(|targets| {
            let wanted = machine.get();
            targets
                .iter()
                .find(|(host, _)| host.as_str() == wanted)
                .or_else(|| targets.first())
                .cloned()
        })
    };
    let options = move || {
        targets
            .get()
            .into_iter()
            .map(|(host, name)| view! { <option value=host.to_string()>{name}</option> })
            .collect_view()
    };
    let help = move || integrations::setup_help(chat.get());
    let save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let target = picked();
        let setup = BotSetup {
            kind: chat.get_untracked(),
            name: name.get_untracked().trim().to_owned(),
            machine: target.clone().map(|(_, name)| name).unwrap_or_default(),
            token: token.get_untracked().trim().to_owned(),
            app_token: app_token.get_untracked().trim().to_owned(),
        };
        // The tokens leave the form before anything is sent.
        token.set(String::new());
        app_token.set(String::new());
        let (Some((host_id, _)), Ok(bot)) = (target, setup.bot()) else {
            let why = setup
                .bot()
                .err()
                .unwrap_or_else(|| "Pick the machine that runs the bot.".to_owned());
            message.set(Some((why, true)));
            return;
        };
        message.set(Some(("Saving the tokens on the hub…".to_owned(), false)));
        saving.set(true);
        let bots = bots.clone();
        spawn_local(async move {
            match save_bot(&bots, &host_id, bot, &setup).await {
                Ok(()) => {
                    // Closed only once the bot is listed: until then Telegram's or Slack's
                    // row would still offer to set it up, and open this sheet again.
                    message.set(Some(("Saved. Listing the bot…".to_owned(), false)));
                    if bots.list(&host_id).await {
                        let bots = bots.clone();
                        spawn_local(async move { bots.details(host_id).await });
                    }
                    close.run(());
                }
                Err(err) => {
                    message.set(Some((err, true)));
                    saving.set(false);
                }
            }
        });
    };
    let title = Signal::derive(move || format!("Add a {} bot", kind_label(chat.get())));
    view! {
        <Sheet title=title close=close kind="add-bot">
            <p class="secondary-text">
                "The tokens go to the machine’s hub as its secrets, never shown again."
            </p>
            <form class="form-fields" on:submit=save>
                <label for="bot-machine">"Machine"</label>
                <select id="bot-machine" on:change=move |ev| machine.set(event_target_value(&ev))>
                    {options}
                </select>
                <label for="bot-chat">"Chat"</label>
                <select
                    id="bot-chat"
                    on:change=move |ev| {
                        let telegram = event_target_value(&ev) == "telegram";
                        chat.set(if telegram { BotKind::Telegram } else { BotKind::Slack });
                    }
                >
                    <option value="slack" selected=kind == BotKind::Slack>"Slack"</option>
                    <option value="telegram" selected=kind == BotKind::Telegram>"Telegram"</option>
                </select>
                <label for="bot-name">"Name, as the chat shows it"</label>
                <input
                    id="bot-name"
                    autocomplete="off"
                    prop:value=move || name.get()
                    on:input=move |ev| name.set(event_target_value(&ev))
                />
                <label for="bot-token">"Bot token"</label>
                <input
                    id="bot-token"
                    type="password"
                    autocomplete="off"
                    prop:value=move || token.get()
                    on:input=move |ev| token.set(event_target_value(&ev))
                />
                <Show when=move || chat.get() == BotKind::Slack>
                    <label for="bot-app-token">"App-level token"</label>
                    <input
                        id="bot-app-token"
                        type="password"
                        autocomplete="off"
                        prop:value=move || app_token.get()
                        on:input=move |ev| app_token.set(event_target_value(&ev))
                    />
                </Show>
                <p class="footnote">
                    {move || help().0}
                    " "
                    <a href=move || help().2 target="_blank" rel="noopener noreferrer">{move || help().1}</a>
                </p>
                {move || message.get().map(|(text, error)| view! {
                    <p class="status" class:error=error role="status">{text}</p>
                })}
                <div class="actions">
                    <button class="primary" type="submit" data-action="save-bot" disabled=move || saving.get()>
                        "Add bot"
                    </button>
                </div>
            </form>
        </Sheet>
    }
}

/// Keeps `setup`'s tokens on `host_id`'s hub, in a set granted to the machine for its own
/// use, then puts `bot` on the machine.
async fn save_bot(bots: &Bots, host_id: &HostId, bot: Bot, setup: &BotSetup) -> Result<(), String> {
    let ctx = &bots.ctx;
    let link = send(ctx, host_id, CommandBody::GetHubLink).await?;
    let hub = ctx
        .machines
        .with_untracked(|machines| integrations::secrets_hub(machines, host_id, &link))?;
    let CommandResult::Secrets { sets, .. } = send(ctx, &hub, CommandBody::ListSecrets).await?
    else {
        return Err("The hub did not list its secrets.".to_owned());
    };
    let set = setup.secret_set();
    if !sets.iter().any(|s| s.name == set) {
        let create = CommandBody::CreateSecretSet {
            set: set.clone(),
            assertion: None,
        };
        send(ctx, &hub, create).await?;
    }
    for (secret, value, what) in setup.tokens() {
        let value = SecretValue::new(value).ok_or("A token is empty or too long.")?;
        let put = CommandBody::PutSecret {
            set: set.clone(),
            name: secret.to_owned(),
            description: format!(
                "{} {what} token of the bot {}",
                kind_label(setup.kind),
                bot.name
            ),
            value,
            assertion: None,
        };
        send(ctx, &hub, put).await?;
    }
    let grant = CommandBody::GrantSecretSet {
        set,
        host_id: host_id.clone(),
        host_use: true,
        assertion: None,
    };
    send(ctx, &hub, grant).await?;
    send(ctx, host_id, CommandBody::PutBot { bot: Box::new(bot) }).await?;
    Ok(())
}

macro_rules! logos {
    ($($name:literal),*) => {
        &[$(($name, include_str!(concat!(
            "../../../apple/HerderKit/Sources/HerderKit/Resources/IntegrationLogos/", $name, ".svg"
        )))),*]
    };
}

/// The logos' SVG files, the Mac app's.
const LOGOS: &[(&str, &str)] = logos!(
    "slack",
    "telegram",
    "github",
    "linear",
    "jira",
    "sentry",
    "discord",
    "playwright",
    "figma",
    "postgresql",
    "pagerduty"
);

/// An integration's tile: its logo in white on its brand's colour, or a neutral tile.
#[component]
fn Logo(name: Option<&'static str>) -> impl IntoView {
    match name.and_then(|name| LOGOS.iter().find(|(logo, _)| *logo == name)) {
        Some((name, svg)) => view! {
            <span class=format!("logo-tile logo-{name}") aria-hidden="true" inner_html=*svg></span>
        }
        .into_any(),
        None => {
            view! { <span class="logo-tile logo-neutral" aria-hidden="true">"#"</span> }.into_any()
        }
    }
}
