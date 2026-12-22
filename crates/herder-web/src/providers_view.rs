//! Providers and accounts: every machine's accounts by provider and login (`ProvidersView`),
//! an account's page (`AccountPage`), Add account (`AddAccountSheet`) and Set up on other
//! machines (`SetUpSheet`).
//!
//! A provider login runs the vendor's own CLI in a login terminal on the machine, as the apps
//! do. The browser shows what it prints, the URL to open and the code it asks for, and types
//! back what the person enters; the login itself, and its token, stay in the CLI's config dir on
//! the machine. Only owners add, sign in, change or remove accounts.

use std::rc::Rc;

use herder_client_core::{Client, ConnectionState, NewAccount, TerminalEvent, TerminalStream};
use herder_protocol::{AccountId, CommandBody, HostId, Provider, Role};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::accounts::{self, Draft, Gap, Kind, Login};
use crate::activity::{self, Job, Phase, Standing};
use crate::app::Ctx;
use crate::composer::provider_name;

/// The size of a login terminal: wide enough that a CLI never wraps its URL.
const COLS: u16 = 200;
const ROWS: u16 = 40;

/// A login, or an install, running in a terminal on a machine: what it printed and where it
/// stands, kept while the page is open, whichever page shows it.
#[derive(Clone)]
pub struct Run {
    /// Tells runs apart while they are listed.
    pub key: u64,
    pub host_id: HostId,
    pub machine: String,
    pub what: What,
    pub output: RwSignal<Vec<u8>>,
    pub phase: RwSignal<Phase>,
    /// The stream, once open, which the person's typing goes to.
    stream: StoredValue<Option<Rc<TerminalStream>>, LocalStorage>,
}

/// What a [`Run`] does.
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// Adds an account with the provider's own login.
    Add(NewAccount),
    /// Logs an existing account in again.
    Again {
        account_id: AccountId,
        title: String,
    },
    /// Installs or updates the provider's CLI.
    Install(Provider),
}

impl Run {
    /// What the job is, for Activity.
    pub fn job(&self) -> Job {
        match self.what {
            What::Add(_) => Job::Login { adds: true },
            What::Again { .. } => Job::Login { adds: false },
            What::Install(_) => Job::Install,
        }
    }

    /// Whether `machines` list the account this run adds.
    pub fn added(&self, machines: &[herder_client_core::Machine]) -> bool {
        let What::Add(account) = &self.what else {
            return false;
        };
        machines.iter().any(|m| {
            m.host_id == self.host_id
                && m.accounts
                    .iter()
                    .any(|a| a.account_id == account.account_id)
        })
    }

    /// How it stands, for Activity, as `machines` list the account it adds.
    pub fn standing(&self, machines: &[herder_client_core::Machine]) -> Standing {
        activity::standing(self.job(), &self.phase.get(), self.added(machines))
    }

    pub fn title(&self) -> String {
        match &self.what {
            What::Add(account) => format!(
                "Signing in {} on {}",
                account
                    .label
                    .clone()
                    .unwrap_or_else(|| account.account_id.to_string()),
                self.machine
            ),
            What::Again { title, .. } => format!("Signing in {title} again on {}", self.machine),
            What::Install(provider) => {
                format!("Installing {} on {}", provider_name(provider), self.machine)
            }
        }
    }
}

/// The logins and installs this browser started, oldest first, and a key for the next: the
/// jobs Activity lists.
#[derive(Clone, Copy)]
pub struct Runs {
    pub list: RwSignal<Vec<Run>>,
    next: RwSignal<u64>,
    client: StoredValue<Client, LocalStorage>,
    /// The app's, which owns each run's signals: a run outlives the page or sheet that
    /// started it.
    owner: StoredValue<Owner, LocalStorage>,
}

impl Runs {
    pub fn new(client: Client) -> Self {
        Self {
            list: RwSignal::new(Vec::new()),
            next: RwSignal::new(0),
            client: StoredValue::new_local(client),
            owner: StoredValue::new_local(Owner::current().unwrap_or_default()),
        }
    }

    /// Starts a run of `what` on `host_id`, in a terminal there that runs on whichever page is
    /// shown.
    pub fn start(&self, host_id: HostId, machine: String, what: What) {
        let key = self.next.get_untracked();
        self.next.set(key + 1);
        let run = self.owner.get_value().with(|| Run {
            key,
            host_id,
            machine,
            what,
            output: RwSignal::new(Vec::new()),
            phase: RwSignal::new(Phase::Starting),
            stream: StoredValue::new_local(None),
        });
        self.list.update(|list| list.push(run.clone()));
        let client = self.client.get_value();
        spawn_local(async move {
            let (host_id, output, phase) = (run.host_id.clone(), run.output, run.phase);
            let stream = match run.what.clone() {
                What::Add(account) => client.add_account(host_id, account, COLS, ROWS).await,
                What::Again { account_id, .. } => {
                    client.log_in_account(host_id, account_id, COLS, ROWS).await
                }
                What::Install(provider) => {
                    client.install_provider(host_id, provider, COLS, ROWS).await
                }
            };
            let stream = match stream {
                Ok(stream) => Rc::new(stream),
                Err(err) => return phase.set(Phase::Failed(err.to_string())),
            };
            phase.set(Phase::Running);
            run.stream.set_value(Some(Rc::clone(&stream)));
            let ended = loop {
                match stream.next().await {
                    Some(TerminalEvent::Output { data }) => output.update(|out| out.extend(data)),
                    Some(TerminalEvent::Reattached) => output.set(Vec::new()),
                    Some(TerminalEvent::Closed { exit_code }) => break exit_code,
                    None => break None,
                }
            };
            run.stream.set_value(None);
            phase.set(Phase::Ended(ended));
        });
    }

    /// Hangs up the run `key` while it runs, which ends it; forgets it once it has ended.
    pub fn close(&self, key: u64) {
        let Some(run) = self
            .list
            .with_untracked(|list| list.iter().find(|run| run.key == key).cloned())
        else {
            return;
        };
        match run.stream.get_value() {
            Some(stream) => {
                let (client, host_id) = (self.client.get_value(), run.host_id.clone());
                let terminal_id = stream.terminal_id();
                spawn_local(async move {
                    let _ = client.close_terminal(host_id, terminal_id).await;
                });
            }
            None => self.list.update(|list| list.retain(|run| run.key != key)),
        }
    }

    /// Forgets every run that has ended.
    pub fn clear_finished(&self) {
        self.list.update(|list| {
            list.retain(|run| matches!(run.phase.get_untracked(), Phase::Starting | Phase::Running))
        });
    }
}

/// What the Providers page shows over its list.
#[derive(Clone, Debug, PartialEq)]
enum Sheet {
    None,
    Add(Option<Provider>),
    SetUp,
}

/// Providers: the logins running now, signed-out accounts, each provider's logins across the
/// fleet, and the CLI versions on each machine. A login opens its account's page.
// screen: providers
#[component]
pub fn Providers(ctx: Ctx, open: Callback<(HostId, AccountId)>) -> impl IntoView {
    let machines = ctx.machines;
    let runs = ctx.runs;
    let sheet = RwSignal::new(Sheet::None);
    let groups = Memo::new(move |_| machines.with(|m| accounts::groups(m)));
    let gaps = Memo::new(move |_| machines.with(|m| accounts::gaps(m)));
    let any_owner = move || {
        machines.with(|m| {
            m.iter()
                .any(|m| m.hosts.is_empty() && m.role == Some(Role::Owner))
        })
    };
    let sheet_ctx = ctx.clone();
    let shown_sheet = move || {
        match sheet.get() {
        Sheet::None => ().into_any(),
        Sheet::Add(provider) => view! {
            <AddAccount
                ctx=sheet_ctx.clone()
                provider=provider
                runs=runs
                close=Callback::new(move |()| sheet.set(Sheet::None))
            />
        }
        .into_any(),
        Sheet::SetUp => view! {
            <SetUp ctx=sheet_ctx.clone() gaps=gaps runs=runs close=Callback::new(move |()| sheet.set(Sheet::None)) />
        }
        .into_any(),
    }
    };
    let signed_out = move || {
        groups
            .get()
            .into_iter()
            .flat_map(|g| g.logins)
            .flat_map(|login| {
                login
                    .places
                    .iter()
                    .filter(|p| p.account.needs_login.is_some() && p.account.endpoint.is_none())
                    .map(|p| (login.clone(), p.clone()))
                    .collect::<Vec<_>>()
            })
            .map(|(login, place)| {
                let title = format!(
                    "{} · {} is signed out on {}",
                    provider_name(&login.provider),
                    login.title,
                    place.machine
                );
                let again = place.owner.then(|| {
                    let place = place.clone();
                    let title = login.title.clone();
                    view! {
                        <button class="secondary" on:click=move |_| runs.start(
                            place.host_id.clone(),
                            place.machine.clone(),
                            What::Again { account_id: place.account.account_id.clone(), title: title.clone() },
                        )>"Sign in again"</button>
                    }
                });
                view! {
                    <div class="callout warning" role="status">
                        <p>{title}</p>
                        {again}
                    </div>
                }
            })
            .collect_view()
    };
    let list = move || {
        let groups = groups.get();
        if groups.is_empty() {
            return view! {
                <div class="empty-state">
                    <p class="empty">"No accounts yet"</p>
                    <p class="secondary-text">"Add an account to start sessions with it."</p>
                </div>
            }
            .into_any();
        }
        groups
            .into_iter()
            .map(|group| {
                let provider = group.provider.clone();
                let name = provider_name(&provider);
                let count = group.logins.len();
                let add = any_owner().then(|| {
                    let provider = provider.clone();
                    let label = format!("Add a {name} account");
                    view! {
                        <button class="secondary small" aria-label=label
                            on:click=move |_| sheet.set(Sheet::Add(Some(provider.clone())))>"Add…"</button>
                    }
                });
                let rows = group
                    .logins
                    .into_iter()
                    .map(|login| view! { <LoginRow login=login open=open /> })
                    .collect_view();
                view! {
                    <section class="page-section provider" data-provider=provider.as_str().to_owned()>
                        <div class="section-head">
                            <h2 class="section-heading">{format!("{name} · {count}")}</h2>
                            {add}
                        </div>
                        <ul class="sessions card">{rows}</ul>
                    </section>
                }
            })
            .collect_view()
            .into_any()
    };
    view! {
        <div class="providers">
            <div class="page-actions">
                <p class="secondary-text">
                    "herder moves a session to the next account when one runs out. A machine login works only on its own machine."
                </p>
                <Show when=move || gaps.with(|g| !g.is_empty())>
                    <button class="secondary" data-action="set-up" on:click=move |_| sheet.set(Sheet::SetUp)>
                        "Set up…"
                    </button>
                </Show>
                <Show when=any_owner>
                    <button class="primary" data-action="add-account" on:click=move |_| sheet.set(Sheet::Add(None))>
                        "Add account"
                    </button>
                </Show>
            </div>
            {shown_sheet}
            <RunList ctx=ctx.clone() runs=runs only=None />
            {signed_out}
            {list}
            <CliVersions ctx=ctx.clone() runs=runs />
        </div>
    }
}

/// A login: its title, where it is, and its tightest usage. It opens its first account.
#[component]
fn LoginRow(login: Login, open: Callback<(HostId, AccountId)>) -> impl IntoView {
    let where_ = login
        .places
        .iter()
        .map(|p| p.machine.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let kind = login
        .places
        .first()
        .map(|p| {
            if p.account.hub_proxy || p.account.provided_by_hub.is_some() {
                "Hub login"
            } else if p.account.endpoint.is_some() {
                "API server"
            } else if p.account.fallback {
                "Fallback"
            } else {
                ""
            }
        })
        .unwrap_or_default();
    let line = [where_, kind.to_owned()]
        .into_iter()
        .chain(login.headroom())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let signed_out = login.signed_out();
    let first = login
        .places
        .first()
        .map(|p| (p.host_id.clone(), p.account.account_id.clone()));
    let id = first
        .as_ref()
        .map(|(_, account)| account.to_string())
        .unwrap_or_default();
    view! {
        <li class="session" data-account=id>
            <button class="task-row" on:click=move |_| if let Some(first) = first.clone() { open.run(first) }>
                <span class=if signed_out { "glyph needs-you" } else { "glyph idle" } aria-hidden="true"></span>
                <span class="task-text">
                    <span class="session-title">{login.title.clone()}</span>
                    <span class="task-line secondary-text">
                        {if signed_out { format!("Signed out · {line}") } else { line }}
                    </span>
                </span>
            </button>
        </li>
    }
}

/// Each provider's CLI on each machine: its version, the latest, and Install or Update for
/// owners, which runs the vendor's installer in a terminal there.
#[component]
fn CliVersions(ctx: Ctx, runs: Runs) -> impl IntoView {
    let machines = ctx.machines;
    let rows = move || {
        machines.with(|machines| {
            machines
                .iter()
                .filter(|m| m.hosts.is_empty() && !m.providers.is_empty())
                .flat_map(|m| {
                    let owner = m.role == Some(Role::Owner)
                        && m.connection == ConnectionState::Connected;
                    m.providers.iter().map(move |status| {
                        let version = match (&status.version, &status.latest_version) {
                            (_, _) if !status.installed => "Not installed".to_owned(),
                            (Some(v), Some(latest)) if v != latest => format!("{v} → {latest}"),
                            (Some(v), _) => v.clone(),
                            (None, _) => "Installed".to_owned(),
                        };
                        let verb = if !status.installed && status.can_install {
                            Some("Install")
                        } else if status.installed && status.can_update {
                            Some("Update")
                        } else {
                            None
                        };
                        let action = verb.filter(|_| owner).map(|verb| {
                            let (host_id, machine, provider) =
                                (m.host_id.clone(), m.name.clone(), status.provider.clone());
                            view! {
                                <button class="secondary small" on:click=move |_| runs.start(
                                    host_id.clone(), machine.clone(), What::Install(provider.clone()),
                                )>{verb}</button>
                            }
                        });
                        view! {
                            <li class="kv-row">
                                <span class="kv-label">{provider_name(&status.provider)}</span>
                                <span class="kv-value secondary-text">{format!("{} · {version}", m.name)}</span>
                                {action}
                            </li>
                        }
                    })
                })
                .collect::<Vec<_>>()
        })
    };
    view! {
        <Show when=move || machines.with(|m| m.iter().any(|m| !m.providers.is_empty()))>
            <section class="page-section cli-versions">
                <h2 class="section-heading">"CLI versions"</h2>
                <ul class="card padded rows-list">{rows}</ul>
            </section>
        </Show>
    }
}

/// The logins and installs running, each a panel: every one, or only those of the account
/// `only` names.
#[component]
fn RunList(ctx: Ctx, runs: Runs, only: Option<(HostId, AccountId)>) -> impl IntoView {
    let shown = move || {
        runs.list.with(|list| {
            list.iter()
                .filter(|run| {
                    only.as_ref().is_none_or(|(host, account)| {
                        &run.host_id == host
                            && matches!(&run.what, What::Again { account_id, .. } if account_id == account)
                    })
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    view! {
        <For each=shown key=|run| run.key let(run)>
            <LoginPanel ctx=ctx.clone() run=run runs=runs />
        </For>
    }
}

/// A login running in the vendor's CLI on the machine: what it printed, its links to open,
/// a field to type the code it asks for, and Cancel, which hangs it up and adds nothing.
#[component]
pub fn LoginPanel(ctx: Ctx, run: Run, runs: Runs) -> impl IntoView {
    let (output, stage) = (run.output, run.phase);
    let typed = RwSignal::new(String::new());
    let slot = run.stream;
    let send = move || {
        let text = typed.get_untracked();
        typed.set(String::new());
        let mut data = text.into_bytes();
        data.push(b'\r');
        slot.with_value(|stream| {
            if let Some(stream) = stream {
                stream.input(data);
            }
        });
    };
    let key = run.key;
    let cancel = move |_| runs.close(key);
    let text = move || output.with(|out| accounts::login_text(out));
    let links = move || {
        accounts::links(&text())
            .into_iter()
            .map(|link| {
                view! {
                    <a class="login-link" href=link.clone() target="_blank" rel="noopener noreferrer">{link.clone()}</a>
                }
            })
            .collect_view()
    };
    // An added account is ready once the machine lists it: herder adds it only when the
    // provider's own check says the login took, which the output says otherwise.
    let machines = ctx.machines;
    let adds_run = run.clone();
    let added = Memo::new(move |_| machines.with(|m| adds_run.added(m)));
    let adds = matches!(run.what, What::Add(_));
    let done = move |text: &'static str| {
        Some(view! { <p class="status success" data-state="done">{text}</p> }.into_any())
    };
    let failed = move |text: String| {
        Some(view! { <p class="error" data-state="failed">{text}</p> }.into_any())
    };
    let ended = move || match stage.get() {
        _ if added.get() => done("Signed in. The account is ready."),
        Phase::Starting => Some(view! { <p class="status">"Starting…"</p> }.into_any()),
        Phase::Running => None,
        Phase::Ended(Some(0)) if adds => {
            failed("The login ended, but the account wasn’t added: the output says why.".to_owned())
        }
        Phase::Ended(Some(0)) => done("Done."),
        Phase::Ended(Some(code)) => failed(format!("It exited with {code}; nothing changed.")),
        Phase::Ended(None) => failed("It ended; nothing changed.".to_owned()),
        Phase::Failed(err) => Some(view! { <p class="error" role="alert">{err}</p> }.into_any()),
    };
    let running = move || matches!(stage.get(), Phase::Running);
    view! {
        <section class="card padded login-panel" data-run=run.key.to_string()>
            <div class="section-head">
                <h2 class="sub-heading">{run.title()}</h2>
                <button class="secondary small" data-action="close-login" on:click=cancel>
                    {move || if running() { "Cancel" } else { "Close" }}
                </button>
            </div>
            <p class="caption secondary-text">
                "The provider’s own CLI runs on the machine. Open its link here, and type the code it asks for; herder never sees the login."
            </p>
            <div class="login-links">{links}</div>
            <pre class="login-output">{text}</pre>
            <Show when=running>
                <form class="inline-add" on:submit=move |ev| { ev.prevent_default(); send(); }>
                    <input
                        class="mono"
                        name="login-input"
                        placeholder="Code, or what the login asks for"
                        aria-label="Type into the login"
                        autocomplete="off"
                        spellcheck="false"
                        prop:value=move || typed.get()
                        on:input=move |ev| typed.set(event_target_value(&ev))
                    />
                    <button class="secondary" type="submit" data-action="login-send">"Send"</button>
                </form>
            </Show>
            {ended}
        </section>
    }
}

/// Add account: the provider, how it signs in, the machines, and its label. A provider login
/// runs on each machine ticked, in a panel on this page; an API server's account is sent to
/// each, and a machine that refuses it says why.
// screen: add-account
#[component]
pub fn AddAccount(
    ctx: Ctx,
    provider: Option<Provider>,
    runs: Runs,
    close: Callback<()>,
) -> impl IntoView {
    let machines = ctx.machines;
    let providers = Memo::new(move |_| machines.with(|m| accounts::providers(m)));
    let draft = RwSignal::new(Draft::new(provider.unwrap_or(Provider::Claude)));
    let targets = Memo::new(move |_| {
        let provider = draft.with(|d| d.provider.clone());
        machines.with(|m| accounts::targets(m, &provider))
    });
    // Unticked machines; every machine an account can be added on starts ticked.
    let unticked = RwSignal::new(Vec::<HostId>::new());
    let failures = RwSignal::new(Vec::<(HostId, String)>::new());
    let more = RwSignal::new(false);
    let sending = RwSignal::new(false);
    let chosen = move || {
        targets.with(|targets| {
            targets
                .iter()
                .filter(|t| t.problem.is_none())
                .filter(|t| !unticked.with(|u| u.contains(&t.host_id)))
                .filter(|t| !failures.with(|f| f.iter().any(|(h, _)| h == &t.host_id)))
                .map(|t| (t.host_id.clone(), t.name.clone()))
                .collect::<Vec<_>>()
        })
    };
    let client = ctx.client.clone();
    let add = move || {
        let chosen = chosen();
        let d = draft.get_untracked();
        if chosen.is_empty() || !d.complete() || sending.get_untracked() {
            return;
        }
        let taken = |host_id: &HostId| {
            machines.with_untracked(|m| {
                m.iter()
                    .find(|m| &m.host_id == host_id)
                    .map(accounts::taken)
                    .unwrap_or_default()
            })
        };
        if !d.uses_endpoint() {
            for (host_id, name) in chosen {
                let account = d.account(&taken(&host_id));
                runs.start(host_id, name, What::Add(account));
            }
            close.run(());
            return;
        }
        sending.set(true);
        let client = client.clone();
        let commands: Vec<(HostId, Option<CommandBody>)> = chosen
            .into_iter()
            .map(|(host_id, _)| {
                let command = d.endpoint_command(&taken(&host_id));
                (host_id, command)
            })
            .collect();
        spawn_local(async move {
            let mut failed = Vec::new();
            for (host_id, command) in commands {
                let Some(command) = command else { continue };
                if let Err(err) = client.send(host_id.clone(), command).await {
                    failed.push((host_id, err.to_string()));
                }
            }
            sending.set(false);
            if failed.is_empty() {
                close.run(());
            } else {
                failures.set(failed);
            }
        });
    };
    let provider_options = move || {
        let current = draft.with(|d| d.provider.clone());
        providers
            .get()
            .into_iter()
            .map(|p| {
                let selected = p == current;
                view! { <option value=p.as_str().to_owned() selected=selected>{provider_name(&p)}</option> }
            })
            .collect_view()
    };
    let machine_rows = move || {
        let targets = targets.get();
        if targets.is_empty() {
            return view! { <p class="secondary-text">"Add a machine first."</p> }.into_any();
        }
        targets
            .into_iter()
            .map(|target| {
                let failure = failures.with(|f| {
                    f.iter()
                        .find(|(h, _)| h == &target.host_id)
                        .map(|(_, why)| why.clone())
                });
                let problem = target.problem.clone().or(failure);
                let host = target.host_id.clone();
                let host_attr = host.to_string();
                let ticked = {
                    let host = host.clone();
                    let able = problem.is_none();
                    move || able && !unticked.with(|u| u.contains(&host))
                };
                view! {
                    <label class="check-row" data-host=host_attr>
                        <input
                            type="checkbox"
                            disabled=problem.is_some()
                            prop:checked=ticked
                            on:change=move |_| unticked.update(|u| {
                                match u.iter().position(|h| h == &host) {
                                    Some(at) => { u.remove(at); }
                                    None => u.push(host.clone()),
                                }
                            })
                        />
                        <span>{target.name.clone()}</span>
                        {problem.map(|p| view! { <span class="caption secondary-text">{p}</span> })}
                    </label>
                }
            })
            .collect_view()
            .into_any()
    };
    let endpoint = move || draft.with(|d| d.uses_endpoint());
    let submit_label = move || {
        let n = chosen().len();
        let verb = if endpoint() { "Add" } else { "Sign in" };
        match (sending.get(), n) {
            (true, _) => "Adding…".to_owned(),
            (_, 1) => format!("{verb} on 1 machine"),
            (_, n) => format!("{verb} on {n} machines"),
        }
    };
    let placeholder = move || draft.with(|d| provider_name(&d.provider));
    view! {
        <form class="card padded sheet add-account" on:submit=move |ev| { ev.prevent_default(); add(); }>
            <div class="section-head">
                <h2 class="sub-heading">"Add account"</h2>
                <button type="button" class="secondary small" on:click=move |_| close.run(())>"Cancel"</button>
            </div>
            <label for="account-provider">"Provider"</label>
            <select
                id="account-provider"
                on:change=move |ev| {
                    let value = event_target_value(&ev);
                    failures.set(Vec::new());
                    draft.update(|d| d.provider = Provider::from(value));
                }
            >
                {provider_options}
            </select>
            <Show when=move || draft.with(|d| accounts::supports_endpoint(&d.provider))>
                <label for="account-kind">"Sign in with"</label>
                <select
                    id="account-kind"
                    on:change=move |ev| {
                        let kind = if event_target_value(&ev) == "endpoint" { Kind::Endpoint } else { Kind::Login };
                        failures.set(Vec::new());
                        draft.update(|d| d.kind = kind);
                    }
                >
                    <option value="login" selected=move || draft.with(|d| d.kind == Kind::Login)>"Provider login"</option>
                    <option value="endpoint" selected=move || draft.with(|d| d.kind == Kind::Endpoint)>"API server"</option>
                </select>
            </Show>
            <p class="label">{move || if endpoint() { "Add on" } else { "Sign in on" }}</p>
            <div class="check-list">{machine_rows}</div>
            <label for="account-label">"Label " <span class="secondary-text">"(optional)"</span></label>
            <input
                id="account-label"
                autocomplete="off"
                placeholder=placeholder
                prop:value=move || draft.with(|d| d.label.clone())
                on:input=move |ev| draft.update(|d| d.label = event_target_value(&ev))
            />
            <p class="caption secondary-text">"How this account is named in herder. Make it one you can tell apart."</p>
            <Show
                when=endpoint
                fallback=move || view! {
                    <button type="button" class="link" on:click=move |_| more.update(|m| *m = !*m)>"More options"</button>
                    <Show when=move || more.get()>
                        <label for="account-config-dir">"Config directory " <span class="secondary-text">"(optional)"</span></label>
                        <input
                            id="account-config-dir"
                            class="mono"
                            autocomplete="off"
                            spellcheck="false"
                            placeholder=move || draft.with(|d| format!("Chosen by herder, such as ~/.{}-work", d.provider.as_str()))
                            prop:value=move || draft.with(|d| d.config_dir.clone())
                            on:input=move |ev| draft.update(|d| d.config_dir = event_target_value(&ev))
                        />
                        <p class="caption secondary-text">"Where the provider’s CLI keeps this login."</p>
                    </Show>
                }
            >
                <label for="account-endpoint">"Server URL"</label>
                <input
                    id="account-endpoint"
                    class="mono"
                    autocomplete="off"
                    spellcheck="false"
                    placeholder="http://127.0.0.1:8317"
                    prop:value=move || draft.with(|d| d.url.clone())
                    on:input=move |ev| draft.update(|d| d.url = event_target_value(&ev))
                />
                <p class="caption secondary-text">"A proxy such as CLIProxyAPI, or a local model server."</p>
                <label for="account-key">"Key"</label>
                <input
                    id="account-key"
                    class="mono"
                    type="password"
                    autocomplete="off"
                    placeholder="The server’s client key"
                    prop:value=move || draft.with(|d| d.key.clone())
                    on:input=move |ev| draft.update(|d| d.key = event_target_value(&ev))
                />
                <p class="caption secondary-text">"The server keeps the provider’s credentials; herder keeps only this key, and never shows it again."</p>
            </Show>
            {move || draft.with(|d| d.problem()).map(|p| view! { <p class="error">{p}</p> })}
            <div class="actions">
                <button
                    class="primary"
                    type="submit"
                    data-action="sign-in-account"
                    disabled=move || sending.get() || chosen().is_empty() || !draft.with(Draft::complete)
                >
                    {submit_label}
                </button>
            </div>
            <p class="caption secondary-text">
                {move || if endpoint() { "Each machine keeps the key; herder never shows it again." } else { "Each machine opens the provider’s own sign-in." }}
            </p>
        </form>
    }
}

/// Set up on other machines: each login some owned machine lacks, and Sign in there, which
/// runs the provider's own login on that machine.
// screen: provider-setup
#[component]
fn SetUp(ctx: Ctx, gaps: Memo<Vec<Gap>>, runs: Runs, close: Callback<()>) -> impl IntoView {
    let machines = ctx.machines;
    let rows = move || {
        let gaps = gaps.get();
        if gaps.is_empty() {
            return view! { <p class="empty">"Every account is on every machine"</p> }.into_any();
        }
        gaps.into_iter()
            .map(|gap| {
                let on = gap
                    .login
                    .places
                    .iter()
                    .map(|p| p.machine.clone())
                    .collect::<Vec<_>>()
                    .join(", ");
                let missing = gap
                    .missing
                    .into_iter()
                    .map(|(host_id, machine)| {
                        let login = gap.login.clone();
                        let name = machine.clone();
                        view! {
                            <div class="kv-row">
                                <span class="kv-value">{machine.clone()}</span>
                                <button class="secondary small" on:click=move |_| {
                                    // Under the label it has elsewhere, and the first id free here.
                                    let label = login.places.first().map(|p| p.account.label.clone()).unwrap_or_default();
                                    let draft = Draft { label, ..Draft::new(login.provider.clone()) };
                                    let taken = machines.with_untracked(|m| {
                                        m.iter().find(|m| m.host_id == host_id).map(accounts::taken).unwrap_or_default()
                                    });
                                    let account = draft.account(&taken);
                                    runs.start(host_id.clone(), name.clone(), What::Add(account));
                                }>"Sign in"</button>
                            </div>
                        }
                    })
                    .collect_view();
                view! {
                    <div class="setup-login">
                        <p>
                            <strong>{format!("{} · {}", provider_name(&gap.login.provider), gap.login.title)}</strong>
                        </p>
                        <p class="caption secondary-text">{format!("On {on}")}</p>
                        {missing}
                    </div>
                }
            })
            .collect_view()
            .into_any()
    };
    view! {
        <div class="card padded sheet provider-setup">
            <div class="section-head">
                <h2 class="sub-heading">"Set up on other machines"</h2>
                <button class="secondary small" on:click=move |_| close.run(())>"Done"</button>
            </div>
            <p class="caption secondary-text">"herder runs the provider’s own login on each machine."</p>
            {rows}
        </div>
    }
}

/// An account's page: what it is and where, its usage, its label and role in rotation, Sign in
/// again and Remove for owners.
// screen: account-page
#[component]
pub fn AccountPage(
    ctx: Ctx,
    host_id: HostId,
    account_id: AccountId,
    back: Callback<()>,
) -> impl IntoView {
    let machines = ctx.machines;
    let runs = ctx.runs;
    let only = Some((host_id.clone(), account_id.clone()));
    let found = {
        let (host_id, account_id) = (host_id.clone(), account_id.clone());
        Memo::new(move |_| {
            machines.with(|m| {
                accounts::find(m, &host_id, &account_id).map(|(machine, account)| {
                    (
                        machine.name.clone(),
                        machine.role == Some(Role::Owner)
                            && machine.connection == ConnectionState::Connected,
                        account.clone(),
                    )
                })
            })
        })
    };
    let error = RwSignal::new(None::<String>);
    let label = RwSignal::new(None::<String>);
    let confirming = RwSignal::new(false);
    let client = ctx.client.clone();
    let send = {
        let host_id = host_id.clone();
        Callback::new(move |(command, done): (CommandBody, bool)| {
            let (client, host_id) = (client.clone(), host_id.clone());
            error.set(None);
            spawn_local(async move {
                match client.send(host_id, command).await {
                    Ok(_) if done => back.run(()),
                    Ok(_) => label.set(None),
                    Err(err) => error.set(Some(err.to_string())),
                }
            });
        })
    };
    let body = move || {
        let Some((machine, owner, account)) = found.get() else {
            return view! {
                <p class="empty">"Account not found"</p>
                <p class="secondary-text">"It was removed, or its machine is not listed any more."</p>
            }
            .into_any();
        };
        let kind = if account.hub_proxy || account.provided_by_hub.is_some() {
            "Hub login"
        } else if account.endpoint.is_some() {
            "API server"
        } else {
            "Provider login"
        };
        let mut facts = vec![
            ("Provider", provider_name(&account.provider)),
            ("Machine", machine.clone()),
            ("Signs in with", kind.to_owned()),
            ("Id", account.account_id.to_string()),
        ];
        if let Some(email) = account.email.clone() {
            facts.push(("Email", email));
        }
        if let Some(endpoint) = account.endpoint.clone() {
            facts.push(("Server", endpoint));
        }
        if let Some(dir) = account.config_dir.clone() {
            facts.push(("Config directory", dir));
        }
        facts.push((
            "Status",
            if account.needs_login.is_some() {
                "Signed out".to_owned()
            } else {
                "Signed in".to_owned()
            },
        ));
        let facts = facts
            .into_iter()
            .map(|(k, v)| {
                view! {
                    <div class="kv-row">
                        <span class="kv-label secondary-text">{k}</span>
                        <span class="kv-value">{v}</span>
                    </div>
                }
            })
            .collect_view();
        let usage = if account.usage.is_empty() {
            view! { <p class="secondary-text">"No limits reported yet"</p> }.into_any()
        } else {
            account
                .usage
                .iter()
                .map(|w| {
                    let left = (100.0 - w.used_percent).clamp(0.0, 100.0);
                    view! {
                        <div class="kv-row usage">
                            <span class="kv-label">{w.window.clone()}</span>
                            <meter min="0" max="100" value=left.to_string()></meter>
                            <span class="secondary-text">{format!("{}% left", left.round())}</span>
                        </div>
                    }
                })
                .collect_view()
                .into_any()
        };
        let settings = owner.then(|| {
            let current = account.label.clone();
            let (id, dir, fallback) = (
                account.account_id.clone(),
                account.config_dir.clone(),
                account.fallback,
            );
            let id2 = id.clone();
            let dir2 = dir.clone();
            let current2 = current.clone();
            let save_label = move || {
                let typed = label.get_untracked().unwrap_or_default();
                let typed = typed.trim();
                if typed.is_empty() || typed == current {
                    return;
                }
                send.run((
                    CommandBody::SetAccountSettings {
                        account_id: id.clone(),
                        label: typed.to_owned(),
                        config_dir: dir.clone(),
                        fallback: None,
                        endpoint: None,
                        key: None,
                        key_secret: None,
                    },
                    false,
                ));
            };
            let shown = account.label.clone();
            view! {
                <form class="inline-add" on:submit=move |ev| { ev.prevent_default(); save_label(); }>
                    <input
                        id="account-rename"
                        aria-label="Label"
                        prop:value=move || label.get().unwrap_or_else(|| shown.clone())
                        on:input=move |ev| label.set(Some(event_target_value(&ev)))
                    />
                    <button class="secondary" type="submit">"Rename"</button>
                </form>
                <label class="kv-row" for="account-role">
                    <span class="kv-value">"In rotation"</span>
                    <select id="account-role" on:change=move |ev| {
                        let fallback = event_target_value(&ev) == "fallback";
                        send.run((
                            CommandBody::SetAccountSettings {
                                account_id: id2.clone(),
                                label: current2.clone(),
                                config_dir: dir2.clone(),
                                fallback: Some(fallback),
                                endpoint: None,
                                key: None,
                                key_secret: None,
                            },
                            false,
                        ));
                    }>
                        <option value="primary" selected=!fallback>"Primary"</option>
                        <option value="fallback" selected=fallback>"Fallback"</option>
                    </select>
                </label>
                <p class="caption secondary-text">"A fallback account is used only when every primary one has run out."</p>
            }
        });
        let actions = owner.then(|| {
            let again = (account.endpoint.is_none() && !account.hub_proxy).then(|| {
                let (host, machine, id, title) = (
                    host_id.clone(),
                    machine.clone(),
                    account.account_id.clone(),
                    account.label.clone(),
                );
                view! {
                    <button class="secondary" data-action="sign-in-again" on:click=move |_| runs.start(
                        host.clone(), machine.clone(), What::Again { account_id: id.clone(), title: title.clone() },
                    )>"Sign in again"</button>
                }
            });
            let id = account.account_id.clone();
            let consequence = format!(
                "Remove {} from {machine}? Its sessions move to another account when they next run; sign in again to add it back.",
                account.label
            );
            view! {
                <div class="actions">
                    {again}
                    <button class="danger" data-action="remove-account" on:click=move |_| confirming.set(true)>"Remove account…"</button>
                </div>
                <Show when=move || confirming.get()>
                    <div class="confirm" role="alertdialog">
                        <p>{consequence.clone()}</p>
                        <div class="actions">
                            <button class="secondary" on:click=move |_| confirming.set(false)>"Cancel"</button>
                            <button class="danger" data-action="confirm-remove" on:click={
                                let id = id.clone();
                                move |_| send.run((CommandBody::RemoveAccount { account_id: id.clone() }, true))
                            }>"Remove"</button>
                        </div>
                    </div>
                </Show>
            }
        });
        view! {
            <section class="page-section">
                <h2 class="section-heading">{account.label.clone()}</h2>
                <div class="card padded kv">{facts}</div>
            </section>
            <section class="page-section">
                <h2 class="section-heading">"Limits"</h2>
                <div class="card padded">{usage}</div>
            </section>
            {settings.map(|settings| view! {
                <section class="page-section">
                    <h2 class="section-heading">"Settings"</h2>
                    <div class="card padded">{settings}</div>
                </section>
            })}
            {actions}
        }
        .into_any()
    };
    view! {
        <div class="account-page" data-account=account_id.to_string()>
            <RunList ctx=ctx.clone() runs=runs only=only />
            {body}
            {move || error.get().map(|e| view! { <p class="error" role="alert">{e}</p> })}
        </div>
    }
}
