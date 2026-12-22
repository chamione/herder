//! Basecamp and Jira, each a hub integration (`docs/specs/trackers.md`), as the Mac app's
//! `TrackerPage`, `JiraTokenSheet`, `ProjectTasksPage` and `TaskSourceSheet`. Each has its row
//! in Integrations, opening its page on a hub: while it is off, owners turn it on; while it is
//! on, the page holds your connection, the project connection, a guide to the owner's OAuth
//! app, how the hub's last check of the tracker went, and Turn off. A Jira project connection
//! may use an API token instead, put on the hub as a secret first and then named.
//!
//! A project's settings open its tasks on each hub: the tracker projects it takes tasks from,
//! the prompt they start with, how many run at once, and the provider, model, account and
//! permission they run with.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    AccountId, CommandBody, CommandResult, ConnectionMethod, ConnectionScope, DEFAULT_JIRA_JQL,
    DEFAULT_TASK_TEMPLATE, HostId, PermissionMode, ProjectId, ProjectTaskSettings, Provider, Role,
    SecretRef, SecretValue, TaskSource, Tracker, TrackerAuth, TrackerConnection,
    TrackerIntegration, TrackerProject,
};

use crate::design::{self, Kind, Tone};
use crate::session_view::Sender;

/// The hub's secret set for what it signs in to trackers with, which no host can be granted.
pub const SECRET_SET: &str = "trackers";

/// The trackers, in Integrations' order.
pub const TRACKERS: [Tracker; 2] = [Tracker::Basecamp, Tracker::Jira];

/// How often an open tracker page asks the hub again: a connection made in the browser shows
/// with no event.
const POLL: Duration = Duration::from_secs(5);

/// The providers a project's tasks may pick, in the order the page lists them.
const PROVIDERS: [Provider; 6] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Cursor,
    Provider::Gemini,
    Provider::Grok,
    Provider::Opencode,
];

/// The most a project's **At once** offers.
const MOST_AT_ONCE: u32 = 20;

/// A tracker's name.
pub fn name(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::Basecamp => "Basecamp",
        Tracker::Jira => "Jira",
    }
}

/// A tracker's logo, by its file among the Mac app's.
pub fn logo(tracker: Tracker) -> &'static str {
    tracker.as_str()
}

/// Opens an address in the browser.
pub type OpenUrl = Rc<dyn Fn(&str)>;

/// How a tracker stands on a hub, for Integrations. A hub this device is not connected to
/// can't be reached, steadily, whatever was last read of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubTracker {
    Asking,
    On,
    /// On, but the agent's tasks are not being found: what to do.
    Attention(&'static str),
    Off,
    Unreachable,
    /// Its herder is too old for trackers: it is not listed.
    TooOld,
    Failed(String),
}

impl HubTracker {
    pub fn of(hub: &Machine, read: Option<&Result<TrackerIntegration, String>>) -> Self {
        if matches!(hub.connection, ConnectionState::Disconnected { .. }) {
            return Self::Unreachable;
        }
        match read {
            None => Self::Asking,
            Some(Err(why)) if why == crate::app::NEWER_HERDER => Self::TooOld,
            Some(Err(why)) => Self::Failed(why.clone()),
            Some(Ok(integration)) => Self::stands(integration),
        }
    }

    /// How `integration` stands: off, on, or on with something to fix.
    pub fn stands(integration: &TrackerIntegration) -> Self {
        if !integration.enabled {
            return Self::Off;
        }
        match &integration.project_connection {
            None => Self::Attention("No project connection"),
            Some(connection) if connection.error.is_some() => Self::Attention("Connect again"),
            Some(_) if integration.error.is_some() => Self::Attention("Last check failed"),
            Some(_) => Self::On,
        }
    }

    pub fn is_on(&self) -> bool {
        matches!(self, Self::On | Self::Attention(_))
    }

    /// "On", "On · Last check failed", "Off", "Can’t reach", or why it couldn't be read.
    pub fn label(&self) -> String {
        match self {
            Self::Asking => String::new(),
            Self::On => "On".to_owned(),
            Self::Attention(what) => format!("On · {what}"),
            Self::Off => "Off".to_owned(),
            Self::Unreachable => "Can’t reach".to_owned(),
            Self::TooOld => crate::app::NEWER_HERDER.to_owned(),
            Self::Failed(why) => why.clone(),
        }
    }

    pub fn tone(&self) -> Option<Tone> {
        match self {
            Self::On => Some(Tone::Success),
            Self::Attention(_) | Self::Failed(_) => Some(Tone::Warning),
            Self::Unreachable => Some(Tone::Neutral),
            Self::Asking | Self::Off | Self::TooOld => None,
        }
    }
}

/// How a connection signs in, in words.
pub fn method_words(method: ConnectionMethod) -> &'static str {
    match method {
        ConnectionMethod::Oauth => "OAuth",
        ConnectionMethod::ApiToken => "API token",
    }
}

/// What a connection's row says under its account's name: "acme · OAuth · since
/// 3 Dec 2026", or why it must be connected again; and its dot's tone.
pub fn connection_words(connection: &TrackerConnection) -> (String, Tone) {
    if let Some(error) = &connection.error {
        return (format!("Connect again: {error}"), Tone::Danger);
    }
    let since = crate::jobs::local(connection.connected_at, &crate::jobs::own_timezone());
    let day = since.split(',').next().unwrap_or(&since);
    (
        format!(
            "{} · {} · since {day}",
            connection.site,
            method_words(connection.method)
        ),
        Tone::Success,
    )
}

/// The secrets the hub reads the owner's OAuth app from, in the `trackers` set: its client id,
/// then its secret.
pub fn app_secrets(tracker: Tracker) -> (&'static str, &'static str) {
    match tracker {
        Tracker::Basecamp => ("BASECAMP_CLIENT_ID", "BASECAMP_CLIENT_SECRET"),
        Tracker::Jira => ("JIRA_CLIENT_ID", "JIRA_CLIENT_SECRET"),
    }
}

/// The address the owner's OAuth app sends people back to: the hub's public URL with
/// `/trackers/callback`.
pub fn callback_url(public_url: &str) -> String {
    format!("{}/trackers/callback", public_url.trim_end_matches('/'))
}

/// Where the owner registers the OAuth app, and what it needs beyond the callback.
pub fn app_steps(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::Basecamp => {
            "Register an app at <a href=\"https://launchpad.37signals.com/integrations\">\
             launchpad.37signals.com/integrations</a>."
        }
        Tracker::Jira => {
            "Create an OAuth 2.0 (3LO) app at \
             <a href=\"https://developer.atlassian.com/console/myapps/\">\
             developer.atlassian.com/console/myapps</a>, and give it the Jira API’s \
             read:jira-work, write:jira-work and read:jira-user scopes."
        }
    }
}

/// A source as its row says it: its tracker project's name, then what narrows it.
pub fn source_words(source: &TaskSource) -> (String, String) {
    let narrows = match (source.tracker, &source.filter) {
        (Tracker::Basecamp, None) => "Every to-do assigned to herder".to_owned(),
        (Tracker::Basecamp, Some(id)) => format!(
            "To-dos assigned to herder in {}",
            source.filter_name.as_deref().unwrap_or(id)
        ),
        (Tracker::Jira, None) => DEFAULT_JIRA_JQL.to_owned(),
        (Tracker::Jira, Some(jql)) => jql.clone(),
    };
    (
        format!("{} · {}", name(source.tracker), source.name),
        narrows,
    )
}

/// The source a picked tracker project makes: narrowed to the Basecamp list `list`, or by the
/// JQL `jql` typed, none when it is the default.
pub fn source_of(
    tracker: Tracker,
    project: &TrackerProject,
    list: Option<&herder_protocol::TrackerList>,
    jql: &str,
) -> TaskSource {
    let (filter, filter_name) = match tracker {
        Tracker::Basecamp => (
            list.map(|list| list.id.clone()),
            list.map(|list| list.name.clone()),
        ),
        Tracker::Jira => {
            let jql = jql.trim();
            (
                (!jql.is_empty() && jql != DEFAULT_JIRA_JQL).then(|| jql.to_owned()),
                None,
            )
        }
    };
    TaskSource {
        tracker,
        tracker_project: project.id.clone(),
        name: project.name.clone(),
        filter,
        filter_name,
    }
}

/// The template a project keeps from what was typed: none when it is the default's or blank.
pub fn template_of(typed: &str) -> Option<String> {
    let trimmed = typed.trim();
    (!trimmed.is_empty() && trimmed != DEFAULT_TASK_TEMPLATE.trim()).then(|| typed.to_owned())
}

/// The accounts of `provider`, or of every provider when none is picked, that the machines
/// list, each once.
pub fn accounts(machines: &[Machine], provider: Option<&Provider>) -> Vec<(AccountId, String)> {
    let mut found: Vec<(AccountId, String)> = Vec::new();
    for account in machines.iter().flat_map(|m| &m.accounts) {
        if provider.is_some_and(|p| p != &account.provider)
            || found.iter().any(|(id, _)| id == &account.account_id)
        {
            continue;
        }
        found.push((
            account.account_id.clone(),
            format!(
                "{} · {}",
                account.label,
                crate::draft::provider_name(&account.provider)
            ),
        ));
    }
    found
}

/// What a hub said.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Load<T> {
    Loaded(T),
    Failed(String),
}

/// Asks `hub`, answering why not as a sentence.
async fn ask(sender: &Sender, hub: &HostId, command: CommandBody) -> Result<CommandResult, String> {
    sender(hub.clone(), command).await
}

/// Puts `value` as `name` in the hub's `trackers` set, creating the set when it lacks it.
async fn put_secret(
    sender: &Sender,
    hub: &HostId,
    name: &str,
    description: String,
    value: &str,
) -> Result<(), String> {
    let value = SecretValue::new(value.trim()).ok_or("A value is empty or too long.")?;
    let CommandResult::Secrets { sets, .. } = ask(sender, hub, CommandBody::ListSecrets).await?
    else {
        return Err("the hub did not list its secrets".to_owned());
    };
    if !sets.iter().any(|set| set.name == SECRET_SET) {
        ask(
            sender,
            hub,
            CommandBody::CreateSecretSet {
                set: SECRET_SET.to_owned(),
                assertion: None,
            },
        )
        .await?;
    }
    ask(
        sender,
        hub,
        CommandBody::PutSecret {
            set: SECRET_SET.to_owned(),
            name: name.to_owned(),
            description,
            value,
            assertion: None,
        },
    )
    .await?;
    Ok(())
}

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .build();
    label.add_css_class("dim-label");
    label
}

fn heading(title: &str, status: &str) -> gtk::Box {
    let heading = gtk::Box::new(gtk::Orientation::Vertical, 4);
    heading.append(&crate::name_label::NameLabel::new(title, &["title-2"]));
    if !status.is_empty() {
        heading.append(&caption(status));
    }
    heading
}

fn clear(column: &gtk::Box) {
    while let Some(child) = column.first_child() {
        column.remove(&child);
    }
}

/// What a tracker's page needs from Integrations.
pub struct Context {
    pub hub: HostId,
    pub hub_name: String,
    pub tracker: Tracker,
    pub sender: Sender,
    /// Whether this device's user owns the hub: only owners turn it on and off and make the
    /// project connection.
    pub owned: bool,
    pub nav: adw::NavigationView,
    pub open_url: OpenUrl,
}

#[derive(Default)]
struct PageState {
    integration: Option<Load<TrackerIntegration>>,
    /// The hub's public URL, the callback's start; `Some(None)` while web artifacts are off.
    public_url: Option<Option<String>>,
    /// Whether the `trackers` set holds the OAuth app's client id and secret.
    app_saved: Option<bool>,
    /// Why the last change failed.
    error: Option<String>,
    /// What the page says after a change, such as where to finish signing in.
    note: Option<String>,
}

/// A tracker's page on a hub. Cheap to clone.
// screen: tracker
#[derive(Clone)]
pub struct TrackerPage {
    root: gtk::Box,
    context: Rc<Context>,
    state: Rc<RefCell<PageState>>,
}

impl TrackerPage {
    /// Opens the tracker of `context` on its hub, on its navigation.
    pub fn open(context: Context) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 18);
        root.set_margin_top(18);
        root.set_margin_bottom(24);
        root.set_margin_start(12);
        root.set_margin_end(12);
        let page = Self {
            root,
            context: Rc::new(context),
            state: Rc::default(),
        };
        let reload = design::icon_button("view-refresh-symbolic", "Reload");
        {
            let page = page.clone();
            reload.connect_clicked(move |_| page.reload());
        }
        let header = adw::HeaderBar::new();
        header.pack_end(&reload);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(
                    &adw::Clamp::builder()
                        .maximum_size(920)
                        .child(&page.root)
                        .build(),
                )
                .build(),
        ));
        page.context.nav.push(
            &adw::NavigationPage::builder()
                .title(name(page.context.tracker))
                .tag("tracker")
                .child(&view)
                .build(),
        );
        page.redraw();
        page.reload();
        let weak = page.root.downgrade();
        let polled = page.clone();
        glib::timeout_add_local(POLL, move || {
            let Some(root) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if root.is_mapped() {
                polled.reload_integration();
            }
            glib::ControlFlow::Continue
        });
        page
    }

    /// Asks the hub how the tracker stands, and, for an owner, its public URL and whether the
    /// OAuth app is saved.
    pub fn reload(&self) {
        self.reload_integration();
        if !self.context.owned {
            return;
        }
        let (page, sender, hub) = (
            self.clone(),
            self.context.sender.clone(),
            self.context.hub.clone(),
        );
        glib::spawn_future_local(async move {
            let public_url = match ask(&sender, &hub, CommandBody::GetWebArtifacts).await {
                Ok(CommandResult::WebArtifacts { web_artifacts }) => Some(
                    web_artifacts
                        .settings
                        .enabled
                        .then_some(web_artifacts.settings.public_url)
                        .flatten(),
                ),
                _ => Some(None),
            };
            let (id, secret) = app_secrets(page.context.tracker);
            let app_saved = match ask(&sender, &hub, CommandBody::ListSecrets).await {
                Ok(CommandResult::Secrets { secrets, .. }) => {
                    Some([id, secret].iter().all(|wanted| {
                        secrets
                            .iter()
                            .any(|s| s.set == SECRET_SET && s.name == *wanted)
                    }))
                }
                _ => None,
            };
            let changed = {
                let mut state = page.state.borrow_mut();
                let changed = state.public_url != public_url || state.app_saved != app_saved;
                state.public_url = public_url;
                state.app_saved = app_saved;
                changed
            };
            if changed {
                page.redraw();
            }
        });
    }

    fn reload_integration(&self) {
        let (page, sender, hub, tracker) = (
            self.clone(),
            self.context.sender.clone(),
            self.context.hub.clone(),
            self.context.tracker,
        );
        glib::spawn_future_local(async move {
            let read = match ask(
                &sender,
                &hub,
                CommandBody::GetTrackerIntegration { tracker },
            )
            .await
            {
                Ok(CommandResult::TrackerIntegration { integration }) => Load::Loaded(integration),
                Ok(_) => Load::Failed("the hub did not say how the tracker stands".to_owned()),
                Err(why) => Load::Failed(why),
            };
            page.took(read);
        });
    }

    /// Takes how the tracker stands: redraws when it changed. A failure to ask again keeps
    /// what was read.
    fn took(&self, read: Load<TrackerIntegration>) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let keep = matches!(read, Load::Failed(_))
                && matches!(state.integration, Some(Load::Loaded(_)));
            if keep || state.integration.as_ref() == Some(&read) {
                false
            } else {
                // A connection made in the browser ends the wait for it.
                if let (Some(Load::Loaded(old)), Load::Loaded(new)) = (&state.integration, &read)
                    && (old.your_connection != new.your_connection
                        || old.project_connection != new.project_connection)
                {
                    state.note = None;
                }
                state.integration = Some(read);
                true
            }
        };
        if changed {
            self.redraw();
        }
    }

    /// Sends a change whose answer is the integration; a refusal shows on the page.
    fn change(&self, command: CommandBody) {
        let (page, sender, hub) = (
            self.clone(),
            self.context.sender.clone(),
            self.context.hub.clone(),
        );
        glib::spawn_future_local(async move {
            match ask(&sender, &hub, command).await {
                Ok(CommandResult::TrackerIntegration { integration }) => {
                    page.state.borrow_mut().error = None;
                    page.took(Load::Loaded(integration));
                    page.redraw();
                }
                Ok(CommandResult::TrackerAuthorize { url }) => {
                    {
                        let mut state = page.state.borrow_mut();
                        state.error = None;
                        state.note = Some(format!(
                            "Sign in to {} in your browser. This page shows the connection \
                             once {} sends you back.",
                            name(page.context.tracker),
                            name(page.context.tracker)
                        ));
                    }
                    (page.context.open_url)(&url);
                    page.redraw();
                }
                Ok(_) => {
                    page.state.borrow_mut().error =
                        Some("the hub did not say how the tracker stands".to_owned());
                    page.redraw();
                }
                Err(why) => {
                    page.state.borrow_mut().error = Some(why);
                    page.redraw();
                    page.reload_integration();
                }
            }
        });
    }

    fn connect(&self, scope: ConnectionScope) {
        self.change(CommandBody::ConnectTracker {
            tracker: self.context.tracker,
            scope,
            auth: TrackerAuth::Oauth,
        });
    }

    fn disconnect(&self, scope: ConnectionScope) {
        self.change(CommandBody::DisconnectTracker {
            tracker: self.context.tracker,
            scope,
        });
    }

    fn redraw(&self) {
        clear(&self.root);
        let tracker = name(self.context.tracker);
        let hub = &self.context.hub_name;
        let state = self.state.borrow();
        let integration = match state.integration.clone() {
            None => {
                self.root.append(&heading(tracker, &format!("on {hub}")));
                self.root
                    .append(&gtk::Spinner::builder().spinning(true).build());
                return;
            }
            Some(Load::Failed(why)) => {
                self.root.append(&heading(tracker, &format!("on {hub}")));
                self.root.append(&design::callout(
                    Tone::Danger,
                    &format!("Couldn’t read {tracker} on {hub}"),
                    &why,
                    &[],
                ));
                return;
            }
            Some(Load::Loaded(integration)) => integration,
        };
        drop(state);
        if !integration.enabled {
            self.setup();
            return;
        }
        let stands = HubTracker::stands(&integration);
        self.root
            .append(&heading(tracker, &format!("{} · on {hub}", stands.label())));
        if let Some(error) = &integration.error {
            self.root.append(&design::callout(
                Tone::Warning,
                &format!("The hub’s last check of {tracker} failed"),
                &format!("{error}. It tries again within a minute."),
                &[],
            ));
        }
        self.notices();
        self.root.append(
            &self.connection_group(ConnectionScope::Yours, integration.your_connection.as_ref()),
        );
        self.root.append(&self.connection_group(
            ConnectionScope::Project,
            integration.project_connection.as_ref(),
        ));
        if self.context.owned {
            self.root.append(&self.app_guide());
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            let said = caption(&format!(
                "Turning it off stops finding and running {tracker} tasks. The connections and \
                 projects’ sources are kept."
            ));
            said.set_hexpand(true);
            row.append(&said);
            let off = design::button("Turn off", Kind::Danger);
            let page = self.clone();
            let tracker = self.context.tracker;
            off.connect_clicked(move |_| {
                page.change(CommandBody::SetTrackerIntegration {
                    tracker,
                    enabled: false,
                });
            });
            row.append(&off);
            self.root.append(&row);
        }
    }

    /// Where to finish signing in, and why the last change failed.
    fn notices(&self) {
        let state = self.state.borrow();
        if let Some(note) = &state.note {
            self.root.append(&design::callout(
                Tone::Info,
                "Finish in your browser",
                note,
                &[],
            ));
        }
        if let Some(error) = &state.error {
            self.root.append(&design::callout(
                Tone::Danger,
                "The hub refused",
                error,
                &[],
            ));
        }
    }

    /// The tracker while it is off: for owners, what it does and Turn on; for members, that it
    /// is off.
    fn setup(&self) {
        let tracker = name(self.context.tracker);
        let hub = &self.context.hub_name;
        self.root
            .append(&heading(tracker, &format!("Off on {hub}")));
        if !self.context.owned {
            self.root.append(&design::callout(
                Tone::Neutral,
                &format!("{tracker} is off on {hub}"),
                "The hub’s owners turn it on.",
                &[],
            ));
            return;
        }
        let what = match self.context.tracker {
            Tracker::Basecamp => "to-dos assigned to herder",
            Tracker::Jira => "issues your projects’ JQL matches",
        };
        self.root.append(&caption(&format!(
            "Take work from {tracker}. {hub} checks it every minute and starts a session on \
             the {what}, on one of your machines marked 24/7, then posts the pull request back. \
             Everyone sees the tasks assigned to them and starts one with Start."
        )));
        self.notices();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.set_halign(gtk::Align::End);
        let on = design::button("Turn on", Kind::Primary);
        let page = self.clone();
        let tracker = self.context.tracker;
        on.connect_clicked(move |_| {
            page.change(CommandBody::SetTrackerIntegration {
                tracker,
                enabled: true,
            });
        });
        row.append(&on);
        self.root.append(&row);
    }

    /// Your connection or the project connection: who it is and how it stands, with Connect
    /// or Disconnect for whoever may change it.
    fn connection_group(
        &self,
        scope: ConnectionScope,
        connection: Option<&TrackerConnection>,
    ) -> adw::PreferencesGroup {
        let tracker = self.context.tracker;
        let (title, about) = match scope {
            ConnectionScope::Yours => (
                "Your connection",
                format!(
                    "Your own {} account: it lists the tasks assigned to you, and posts on the \
                     tasks you start in projects with no project connection.",
                    name(tracker)
                ),
            ),
            ConnectionScope::Project => (
                "Project connection",
                "A dedicated herder account, which may be a paid seat. It finds the agent’s \
                 tasks, runs them, and posts every comment on linked projects."
                    .to_owned(),
            ),
        };
        let group = design::group(title, None);
        group.set_description(Some(&about));
        let may = scope == ConnectionScope::Yours || self.context.owned;
        let mut buttons: Vec<gtk::Widget> = Vec::new();
        let row = match connection {
            Some(connection) => {
                let (words, tone) = connection_words(connection);
                if may && connection.error.is_some() {
                    let again = design::button("Connect again", Kind::Primary);
                    let page = self.clone();
                    again.connect_clicked(move |_| page.connect(scope));
                    buttons.push(again.upcast());
                }
                if may {
                    let off = design::button("Disconnect", Kind::Danger);
                    let page = self.clone();
                    off.connect_clicked(move |_| page.disconnect(scope));
                    buttons.push(off.upcast());
                }
                design::status_row(
                    &connection.account_name,
                    &words,
                    Some(tone),
                    None,
                    &buttons,
                    false,
                )
            }
            None => {
                if may {
                    let connect = design::button("Connect…", Kind::Primary);
                    let page = self.clone();
                    connect.connect_clicked(move |_| page.connect(scope));
                    buttons.push(connect.upcast());
                }
                if may && scope == ConnectionScope::Project && tracker == Tracker::Jira {
                    let token = design::button("Use an API token…", Kind::Secondary);
                    let page = self.clone();
                    token.connect_clicked(move |button| page.api_token(button));
                    buttons.push(token.upcast());
                }
                let said = if may {
                    format!("Sign in with {}", name(tracker))
                } else {
                    "Only the hub’s owners connect it".to_owned()
                };
                design::status_row("Not connected", &said, None, None, &buttons, false)
            }
        };
        group.add(&row);
        group
    }

    /// How the owner sets up the OAuth app both connections sign in through: where to
    /// register it, its callback, and its client id and secret, kept as hub secrets.
    fn app_guide(&self) -> adw::PreferencesGroup {
        let tracker = self.context.tracker;
        let state = self.state.borrow();
        let group = design::group("OAuth app", None);
        group.set_description(Some(&format!(
            "{} signs people in through your own OAuth app. herder ships none: it would need a \
             client secret every hub shares.",
            name(tracker)
        )));
        let saved = state.app_saved == Some(true);
        let guide = adw::ExpanderRow::builder()
            .title(if saved {
                "Set up on the hub"
            } else {
                "Set up the OAuth app"
            })
            .subtitle(if saved {
                "Its client id and secret are hub secrets"
            } else {
                "Needed to connect with OAuth"
            })
            .expanded(!saved)
            .build();
        let step = |number: u32, text: &str| {
            let label = gtk::Label::builder()
                .label(format!("{number}. {text}"))
                .use_markup(true)
                .wrap(true)
                .xalign(0.0)
                .margin_top(8)
                .margin_bottom(8)
                .margin_start(12)
                .margin_end(12)
                .build();
            let row = gtk::ListBoxRow::builder()
                .activatable(false)
                .child(&label)
                .build();
            guide.add_row(&row);
        };
        step(1, app_steps(tracker));
        match state.public_url.as_ref() {
            Some(Some(url)) => {
                let callback = callback_url(url);
                step(2, "Set its callback, or redirect URL, to:");
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(&callback))
                    .build();
                row.add_css_class("monospace");
                let copy = design::icon_button("edit-copy-symbolic", "Copy");
                copy.connect_clicked(move |button| button.clipboard().set_text(&callback));
                row.add_suffix(&copy);
                guide.add_row(&row);
            }
            Some(None) => step(
                2,
                &format!(
                    "Turn on web artifacts on {} first: the app sends people back to the hub’s \
                     public address.{}",
                    self.context.hub_name,
                    if tracker == Tracker::Jira {
                        " Without one, connect the project with an API token."
                    } else {
                        ""
                    }
                ),
            ),
            None => step(
                2,
                "Set its callback to the hub’s public address followed by /trackers/callback.",
            ),
        }
        step(3, "Paste its client id and secret. They stay on the hub.");
        let (id_name, secret_name) = app_secrets(tracker);
        let id = adw::EntryRow::builder().title("Client id").build();
        let secret = adw::PasswordEntryRow::builder()
            .title("Client secret")
            .build();
        let save = design::button("Save", Kind::Primary);
        let message = caption("");
        message.set_margin_top(6);
        message.set_margin_bottom(6);
        message.set_margin_start(12);
        message.set_visible(false);
        guide.add_row(&id);
        guide.add_row(&secret);
        let foot = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        foot.set_margin_top(6);
        foot.set_margin_bottom(6);
        foot.set_margin_end(12);
        message.set_hexpand(true);
        foot.append(&message);
        foot.append(&save);
        guide.add_row(
            &gtk::ListBoxRow::builder()
                .activatable(false)
                .child(&foot)
                .build(),
        );
        let page = self.clone();
        save.connect_clicked(move |save| {
            let (client_id, client_secret) = (id.text().to_string(), secret.text().to_string());
            if client_id.trim().is_empty() || client_secret.trim().is_empty() {
                crate::mcp::show(&message, "Paste both the client id and secret.", true);
                return;
            }
            secret.set_text("");
            save.set_sensitive(false);
            crate::mcp::show(&message, "Saving on the hub…", false);
            let (page, message, save) = (page.clone(), message.clone(), save.clone());
            glib::spawn_future_local(async move {
                let (sender, hub) = (&page.context.sender, &page.context.hub);
                let what = name(page.context.tracker);
                let saved = async {
                    put_secret(
                        sender,
                        hub,
                        id_name,
                        format!("{what} OAuth app's client id"),
                        &client_id,
                    )
                    .await?;
                    put_secret(
                        sender,
                        hub,
                        secret_name,
                        format!("{what} OAuth app's client secret"),
                        &client_secret,
                    )
                    .await
                }
                .await;
                save.set_sensitive(true);
                match saved {
                    Ok(()) => page.reload(),
                    Err(why) => crate::mcp::show(&message, &why, true),
                }
            });
        });
        group.add(&guide);
        group
    }

    /// Connects Jira's project connection with an API token: put on the hub as a secret, then
    /// named, so it never travels in the tracker command.
    // screen: tracker-api-token
    fn api_token(&self, anchor: &gtk::Button) {
        let site = adw::EntryRow::builder()
            .title("Site, such as example.atlassian.net")
            .build();
        let email = adw::EntryRow::builder()
            .title("The herder account’s email")
            .build();
        let token = adw::PasswordEntryRow::builder()
            .title("API token")
            .activates_default(true)
            .build();
        let rows = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        rows.add_css_class("boxed-list");
        rows.append(&site);
        rows.append(&email);
        rows.append(&token);
        let message = caption("");
        message.set_visible(false);
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 6);
        fields.append(&rows);
        fields.append(&message);
        let dialog = adw::AlertDialog::builder()
            .heading("Connect with an API token")
            .body(
                "Make a token at id.atlassian.com, under Security, signed in as the herder \
                 account. It doesn’t expire. It goes to the hub as a secret, never shown again.",
            )
            .extra_child(&fields)
            .default_response("connect")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("connect", "Connect")]);
        dialog.set_response_appearance("connect", adw::ResponseAppearance::Suggested);
        let page = self.clone();
        dialog.connect_response(Some("connect"), move |dialog, _| {
            dialog.set_can_close(false);
            let (site, email, value) = (
                site.text().trim().to_owned(),
                email.text().trim().to_owned(),
                token.text().trim().to_owned(),
            );
            if site.is_empty() || email.is_empty() || value.is_empty() {
                crate::mcp::show(&message, "Give the site, the email and the token.", true);
                dialog.set_can_close(true);
                let dialog = dialog.clone();
                glib::idle_add_local_once(move || dialog.set_can_close(false));
                return;
            }
            // The token leaves the form before anything is sent.
            token.set_text("");
            crate::mcp::show(&message, "Checking the token with Jira…", false);
            dialog.set_response_enabled("connect", false);
            let (page, dialog, message) = (page.clone(), dialog.clone(), message.clone());
            glib::spawn_future_local(async move {
                match page.connect_token(site, email, &value).await {
                    Ok(integration) => {
                        dialog.set_can_close(true);
                        dialog.force_close();
                        page.state.borrow_mut().error = None;
                        page.took(Load::Loaded(integration));
                        page.redraw();
                    }
                    Err(why) => {
                        crate::mcp::show(&message, &why, true);
                        dialog.set_can_close(true);
                        dialog.set_response_enabled("connect", true);
                    }
                }
            });
        });
        dialog.present(Some(anchor));
    }

    async fn connect_token(
        &self,
        site: String,
        email: String,
        value: &str,
    ) -> Result<TrackerIntegration, String> {
        let (sender, hub) = (&self.context.sender, &self.context.hub);
        let secret = "JIRA_API_TOKEN";
        put_secret(
            sender,
            hub,
            secret,
            format!("Jira API token of {email}"),
            value,
        )
        .await?;
        match ask(
            sender,
            hub,
            CommandBody::ConnectTracker {
                tracker: Tracker::Jira,
                scope: ConnectionScope::Project,
                auth: TrackerAuth::ApiToken {
                    site,
                    email,
                    secret: SecretRef {
                        set: Some(SECRET_SET.to_owned()),
                        name: secret.to_owned(),
                    },
                },
            },
        )
        .await?
        {
            CommandResult::TrackerIntegration { integration } => Ok(integration),
            _ => Err("the hub did not say how the tracker stands".to_owned()),
        }
    }
}

/// The hubs a project's tasks may be set on: those this device owns or is a member of.
pub fn task_hubs(machines: &[Machine]) -> Vec<&Machine> {
    machines
        .iter()
        .filter(|m| crate::hub::is_hub(m) && m.role.is_some())
        .collect()
}

/// A project's tasks on a hub, as a dialog over its settings: its sources, prompt, At once,
/// provider, model, account and permission. Owners change them; each change goes to the hub
/// at once. Cheap to clone.
// screen: project-tasks
#[derive(Clone)]
pub struct ProjectTasks {
    dialog: adw::Dialog,
    page: adw::PreferencesPage,
    hub: HostId,
    owned: bool,
    sender: Sender,
    machines: Rc<Vec<Machine>>,
    state: Rc<RefCell<TasksState>>,
}

#[derive(Default)]
struct TasksState {
    settings: Option<Load<ProjectTaskSettings>>,
    error: Option<String>,
    groups: Vec<adw::PreferencesGroup>,
}

impl ProjectTasks {
    /// Opens the tasks of `project_id` on `hub` over `anchor`.
    pub fn open(
        anchor: &impl IsA<gtk::Widget>,
        hub: &Machine,
        project_id: &ProjectId,
        project_name: &str,
        machines: &[Machine],
        sender: Sender,
    ) -> Self {
        let page = adw::PreferencesPage::new();
        let header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(
                &format!("Tasks · {project_name}"),
                &format!("Basecamp and Jira, on {}", hub.name),
            ))
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title("Tasks")
            .content_width(620)
            .content_height(760)
            .child(&view)
            .build();
        let this = Self {
            dialog,
            page,
            hub: hub.host_id.clone(),
            owned: hub.role == Some(Role::Owner),
            sender,
            machines: Rc::new(machines.to_vec()),
            state: Rc::default(),
        };
        this.redraw();
        this.reload(project_id.clone());
        this.dialog.present(Some(anchor));
        this
    }

    fn reload(&self, project_id: ProjectId) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let read = match ask(
                &this.sender,
                &this.hub,
                CommandBody::GetTaskSettings { project_id },
            )
            .await
            {
                Ok(CommandResult::TaskSettings { settings }) => Load::Loaded(settings),
                Ok(_) => Load::Failed("the hub did not send the project’s tasks".to_owned()),
                Err(why) => Load::Failed(why),
            };
            this.state.borrow_mut().settings = Some(read);
            this.redraw();
        });
    }

    /// Sends `settings` to the hub, showing them at once; on a refusal, back to the hub's.
    fn set(&self, settings: ProjectTaskSettings) {
        let before = self.state.borrow().settings.clone();
        self.state.borrow_mut().settings = Some(Load::Loaded(settings.clone()));
        let this = self.clone();
        let project_id = settings.project_id.clone();
        glib::spawn_future_local(async move {
            match ask(
                &this.sender,
                &this.hub,
                CommandBody::SetTaskSettings { settings },
            )
            .await
            {
                Ok(CommandResult::TaskSettings { settings }) => {
                    let mut state = this.state.borrow_mut();
                    state.error = None;
                    state.settings = Some(Load::Loaded(settings));
                }
                Ok(_) => {
                    this.state.borrow_mut().error =
                        Some("the hub did not send the project’s tasks".to_owned());
                }
                Err(why) => {
                    let mut state = this.state.borrow_mut();
                    state.error = Some(why);
                    state.settings = before;
                }
            }
            this.redraw();
            if this.state.borrow().error.is_some() {
                this.reload(project_id);
            }
        });
    }

    fn redraw(&self) {
        for group in std::mem::take(&mut self.state.borrow_mut().groups) {
            self.page.remove(&group);
        }
        let mut groups = Vec::new();
        let read = self.state.borrow().settings.clone();
        match read {
            None => {
                let group = adw::PreferencesGroup::new();
                group.add(&gtk::Spinner::builder().spinning(true).build());
                groups.push(group);
            }
            Some(Load::Failed(why)) => {
                let group = adw::PreferencesGroup::new();
                group.add(&design::callout(
                    Tone::Danger,
                    "Couldn’t read the project’s tasks",
                    &why,
                    &[],
                ));
                groups.push(group);
            }
            Some(Load::Loaded(settings)) => {
                if !self.owned {
                    let group = adw::PreferencesGroup::new();
                    group.add(&design::callout(
                        Tone::Info,
                        "Only the hub’s owners change these settings",
                        "",
                        &[],
                    ));
                    groups.push(group);
                }
                if let Some(error) = self.state.borrow().error.as_ref() {
                    let group = adw::PreferencesGroup::new();
                    group.add(&design::callout(
                        Tone::Danger,
                        "That didn’t save",
                        error,
                        &[],
                    ));
                    groups.push(group);
                }
                groups.push(self.sources(&settings));
                groups.push(self.runs(&settings));
                groups.push(self.template(&settings));
            }
        }
        for group in &groups {
            self.page.add(group);
        }
        self.state.borrow_mut().groups = groups;
    }

    /// The tracker projects it takes tasks from, each removable, and Add source.
    fn sources(&self, settings: &ProjectTaskSettings) -> adw::PreferencesGroup {
        let add = design::button("Add source…", Kind::Secondary);
        add.set_sensitive(self.owned);
        let this = self.clone();
        let current = settings.clone();
        add.connect_clicked(move |button| source_editor(button, &this, &current));
        let group = design::group("Sources", Some(&add));
        group.set_description(Some(
            "The tracker projects this project takes the agent’s tasks from. A tracker project \
             feeds one herder project only.",
        ));
        if settings.sources.is_empty() {
            group.add(
                &adw::ActionRow::builder()
                    .title("No sources yet")
                    .subtitle("Tasks still start from Start on the Tasks screen")
                    .build(),
            );
        }
        for (index, source) in settings.sources.iter().enumerate() {
            let (title, narrows) = source_words(source);
            let remove = design::icon_button("user-trash-symbolic", "Remove");
            remove.set_sensitive(self.owned);
            let (this, current) = (self.clone(), settings.clone());
            remove.connect_clicked(move |_| {
                let mut changed = current.clone();
                changed.sources.remove(index);
                this.set(changed);
            });
            let row = design::data_row(
                &title,
                &narrows,
                &crate::integrations::logo(Some(logo(source.tracker)), 28),
                &[remove.upcast()],
                false,
            );
            group.add(&row);
        }
        group
    }

    /// How its tasks run: At once, provider, model, account and permission.
    fn runs(&self, settings: &ProjectTaskSettings) -> adw::PreferencesGroup {
        let group = design::group("How tasks run", None);
        group.set_description(Some(
            "On one of the hub’s owners’ machines marked 24/7. Tasks started by hand don’t \
             count toward At once.",
        ));
        group.set_sensitive(self.owned);
        let at_once = adw::SpinRow::with_range(1.0, f64::from(MOST_AT_ONCE), 1.0);
        at_once.set_title("At once");
        at_once.set_subtitle("Further tasks wait as queued");
        at_once.set_value(f64::from(settings.at_once));
        {
            let (this, current) = (self.clone(), settings.clone());
            at_once.connect_value_notify(move |row| {
                // In range by the row's own bounds.
                let value = row.value().round().clamp(1.0, f64::from(MOST_AT_ONCE)) as u32;
                if value != current.at_once {
                    this.set(ProjectTaskSettings {
                        at_once: value,
                        ..current.clone()
                    });
                }
            });
        }
        group.add(&at_once);

        let mut names = vec!["The project’s".to_owned()];
        names.extend(PROVIDERS.iter().map(crate::draft::provider_name));
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let provider = adw::ComboRow::builder()
            .title("Provider")
            .model(&gtk::StringList::new(&refs))
            .build();
        let index = settings
            .provider
            .as_ref()
            .and_then(|p| PROVIDERS.iter().position(|q| q == p))
            .map_or(0, |i| i + 1);
        provider.set_selected(u32::try_from(index).unwrap_or(0));
        {
            let (this, current) = (self.clone(), settings.clone());
            provider.connect_selected_notify(move |row| {
                let picked = (row.selected() as usize)
                    .checked_sub(1)
                    .and_then(|i| PROVIDERS.get(i).cloned());
                if picked != current.provider {
                    this.set(ProjectTaskSettings {
                        provider: picked,
                        account_id: None,
                        ..current.clone()
                    });
                }
            });
        }
        group.add(&provider);

        let model = adw::EntryRow::builder()
            .title("Model, the provider’s default when blank")
            .text(settings.model.as_deref().unwrap_or(""))
            .show_apply_button(true)
            .build();
        {
            let (this, current) = (self.clone(), settings.clone());
            model.connect_apply(move |row| {
                let typed = row.text().trim().to_owned();
                this.set(ProjectTaskSettings {
                    model: (!typed.is_empty()).then_some(typed),
                    ..current.clone()
                });
            });
        }
        group.add(&model);

        let listed = accounts(&self.machines, settings.provider.as_ref());
        let mut names = vec!["Most room left".to_owned()];
        names.extend(listed.iter().map(|(_, label)| label.clone()));
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let account = adw::ComboRow::builder()
            .title("Account")
            .subtitle("Rotates to another when it runs out")
            .model(&gtk::StringList::new(&refs))
            .build();
        let index = settings
            .account_id
            .as_ref()
            .and_then(|a| listed.iter().position(|(id, _)| id == a))
            .map_or(0, |i| i + 1);
        account.set_selected(u32::try_from(index).unwrap_or(0));
        {
            let (this, current) = (self.clone(), settings.clone());
            account.connect_selected_notify(move |row| {
                let picked = (row.selected() as usize)
                    .checked_sub(1)
                    .and_then(|i| listed.get(i))
                    .map(|(id, _)| id.clone());
                if picked != current.account_id {
                    this.set(ProjectTaskSettings {
                        account_id: picked,
                        ..current.clone()
                    });
                }
            });
        }
        group.add(&account);

        let modes = crate::project_settings::MODES;
        let labels: Vec<&str> = modes
            .iter()
            .map(|m| crate::project_settings::mode_label(*m))
            .collect();
        let permission = adw::ComboRow::builder()
            .title("Permission")
            .subtitle("No more than each machine allows for hub work")
            .model(&gtk::StringList::new(&labels))
            .build();
        let index = modes
            .iter()
            .position(|m| *m == settings.permission)
            .unwrap_or(modes.len() - 1);
        permission.set_selected(u32::try_from(index).unwrap_or(0));
        {
            let (this, current) = (self.clone(), settings.clone());
            permission.connect_selected_notify(move |row| {
                let picked: PermissionMode = modes
                    .get(row.selected() as usize)
                    .copied()
                    .unwrap_or(PermissionMode::FullAccess);
                if picked != current.permission {
                    this.set(ProjectTaskSettings {
                        permission: picked,
                        ..current.clone()
                    });
                }
            });
        }
        group.add(&permission);
        group
    }

    /// The prompt a task's session starts with, the default's text until it is changed.
    fn template(&self, settings: &ProjectTaskSettings) -> adw::PreferencesGroup {
        let save = design::button("Save", Kind::Secondary);
        save.set_sensitive(self.owned);
        let group = design::group("Prompt", Some(&save));
        group.set_description(Some(
            "The first prompt of each task’s session. {title}, {url}, {description}, \
             {comments}, {attachments} and {tracker} are filled in from the task.",
        ));
        let text = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(10)
            .bottom_margin(10)
            .left_margin(12)
            .right_margin(12)
            .accepts_tab(false)
            .editable(self.owned)
            .build();
        text.add_css_class("monospace");
        text.buffer().set_text(
            settings
                .template
                .as_deref()
                .unwrap_or(DEFAULT_TASK_TEMPLATE),
        );
        let frame = gtk::Frame::builder()
            .child(
                &gtk::ScrolledWindow::builder()
                    .min_content_height(220)
                    .hscrollbar_policy(gtk::PolicyType::Never)
                    .child(&text)
                    .build(),
            )
            .build();
        frame.add_css_class("view");
        group.add(&frame);
        {
            let (this, current, text) = (self.clone(), settings.clone(), text.clone());
            save.connect_clicked(move |_| {
                let buffer = text.buffer();
                let typed = buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .to_string();
                this.set(ProjectTaskSettings {
                    template: template_of(&typed),
                    ..current.clone()
                });
            });
        }
        if settings.template.is_some() && self.owned {
            let reset = design::button("Use the default", Kind::Ghost);
            reset.set_halign(gtk::Align::Start);
            reset.set_margin_top(6);
            let (this, current) = (self.clone(), settings.clone());
            reset.connect_clicked(move |_| {
                this.set(ProjectTaskSettings {
                    template: None,
                    ..current.clone()
                });
            });
            group.add(&reset);
        }
        group
    }
}

/// Adds a source to the project's: a tracker, one of its projects the project connection sees,
/// and for Basecamp a to-do list, for Jira the JQL its issues match.
// screen: task-source
fn source_editor(anchor: &gtk::Button, tasks: &ProjectTasks, settings: &ProjectTaskSettings) {
    let tracker = adw::ComboRow::builder()
        .title("Tracker")
        .model(&gtk::StringList::new(&TRACKERS.map(name)))
        .build();
    let project = adw::ComboRow::builder()
        .title("Project")
        .model(&gtk::StringList::new(&[]))
        .sensitive(false)
        .build();
    let list = adw::ComboRow::builder()
        .title("To-do list")
        .model(&gtk::StringList::new(&["The whole project"]))
        .build();
    let jql = adw::EntryRow::builder()
        .title("JQL")
        .text(DEFAULT_JIRA_JQL)
        .build();
    jql.add_css_class("monospace");
    let rows = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    rows.add_css_class("boxed-list");
    rows.append(&tracker);
    rows.append(&project);
    rows.append(&list);
    rows.append(&jql);
    let message = caption("");
    message.set_visible(false);
    let fields = gtk::Box::new(gtk::Orientation::Vertical, 6);
    fields.append(&rows);
    fields.append(&message);
    let dialog = adw::AlertDialog::builder()
        .heading("Add source")
        .body(
            "The projects the project connection sees. Basecamp tasks are to-dos assigned to \
             herder; Jira tasks are the issues the JQL matches.",
        )
        .extra_child(&fields)
        .default_response("add")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", "Cancel"), ("add", "Add")]);
    dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    dialog.set_response_enabled("add", false);
    let listed: Rc<RefCell<Vec<TrackerProject>>> = Rc::default();
    // The lists of the project picked, for Basecamp.
    let show_lists = {
        let (listed, list) = (Rc::clone(&listed), list.clone());
        move |picked: u32| {
            let mut names = vec!["The whole project".to_owned()];
            if let Some(project) = listed.borrow().get(picked as usize) {
                names.extend(project.lists.iter().map(|l| l.name.clone()));
            }
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            list.set_model(Some(&gtk::StringList::new(&refs)));
            list.set_selected(0);
        }
    };
    {
        let show_lists = show_lists.clone();
        project.connect_selected_notify(move |row| show_lists(row.selected()));
    }
    let load = {
        let (sender, hub) = (tasks.sender.clone(), tasks.hub.clone());
        let (listed, project, list, jql, message, dialog) = (
            Rc::clone(&listed),
            project.clone(),
            list.clone(),
            jql.clone(),
            message.clone(),
            dialog.clone(),
        );
        let taken: Vec<String> = settings
            .sources
            .iter()
            .map(|s| format!("{}/{}", s.tracker.as_str(), s.tracker_project))
            .collect();
        move |picked: Tracker| {
            list.set_visible(picked == Tracker::Basecamp);
            jql.set_visible(picked == Tracker::Jira);
            project.set_sensitive(false);
            project.set_model(Some(&gtk::StringList::new(&[])));
            dialog.set_response_enabled("add", false);
            crate::mcp::show(
                &message,
                &format!("Asking {} for its projects…", name(picked)),
                false,
            );
            let (sender, hub, listed, project, message, dialog, show_lists, taken) = (
                sender.clone(),
                hub.clone(),
                Rc::clone(&listed),
                project.clone(),
                message.clone(),
                dialog.clone(),
                show_lists.clone(),
                taken.clone(),
            );
            glib::spawn_future_local(async move {
                let read = ask(
                    &sender,
                    &hub,
                    CommandBody::ListTrackerProjects { tracker: picked },
                )
                .await;
                match read {
                    Ok(CommandResult::TrackerProjects { projects }) => {
                        let projects: Vec<TrackerProject> = projects
                            .into_iter()
                            .filter(|p| !taken.contains(&format!("{}/{}", picked.as_str(), p.id)))
                            .collect();
                        let names: Vec<&str> = projects.iter().map(|p| p.name.as_str()).collect();
                        project.set_model(Some(&gtk::StringList::new(&names)));
                        let none = projects.is_empty();
                        *listed.borrow_mut() = projects;
                        project.set_sensitive(!none);
                        dialog.set_response_enabled("add", !none);
                        if none {
                            crate::mcp::show(
                                &message,
                                "The project connection sees no other project.",
                                true,
                            );
                        } else {
                            message.set_visible(false);
                            project.set_selected(0);
                            show_lists(0);
                        }
                    }
                    Ok(_) => crate::mcp::show(&message, "The hub listed no projects.", true),
                    Err(why) => crate::mcp::show(&message, &why, true),
                }
            });
        }
    };
    load(Tracker::Basecamp);
    tracker.connect_selected_notify(move |row| {
        load(
            TRACKERS
                .get(row.selected() as usize)
                .copied()
                .unwrap_or(Tracker::Basecamp),
        );
    });
    let (tasks, current) = (tasks.clone(), settings.clone());
    dialog.connect_response(Some("add"), move |_, _| {
        let picked = TRACKERS
            .get(tracker.selected() as usize)
            .copied()
            .unwrap_or(Tracker::Basecamp);
        let projects = listed.borrow();
        let Some(chosen) = projects.get(project.selected() as usize) else {
            return;
        };
        let lists = (list.selected() as usize)
            .checked_sub(1)
            .and_then(|i| chosen.lists.get(i));
        let mut changed = current.clone();
        changed
            .sources
            .push(source_of(picked, chosen, lists, &jql.text()));
        tasks.set(changed);
    });
    dialog.present(Some(anchor));
}

/// Made-up trackers on `home-hub` for the tests and screenshots.
#[cfg(test)]
pub mod fixtures {
    use super::*;
    use herder_protocol::{PersonId, Timestamp, TrackerList};

    pub fn connection(account: &str, site: &str, method: ConnectionMethod) -> TrackerConnection {
        TrackerConnection {
            method,
            account_name: account.to_owned(),
            site: site.to_owned(),
            connected_by: PersonId::new("p-owner"),
            connected_at: Timestamp::from_second(1_796_000_000).expect("a time"),
            error: None,
        }
    }

    /// Basecamp on, both connected; Jira on, with a failed check and no project connection.
    pub fn integration(tracker: Tracker, enabled: bool) -> TrackerIntegration {
        match tracker {
            Tracker::Basecamp => TrackerIntegration {
                tracker,
                enabled,
                project_connection: Some(connection("herder", "Acme", ConnectionMethod::Oauth)),
                your_connection: Some(connection("Ada Admin", "Acme", ConnectionMethod::Oauth)),
                error: None,
            },
            Tracker::Jira => TrackerIntegration {
                tracker,
                enabled,
                project_connection: None,
                your_connection: None,
                error: Some("Jira answered 503 Service Unavailable".to_owned()),
            },
        }
    }

    pub fn projects(tracker: Tracker) -> Vec<TrackerProject> {
        match tracker {
            Tracker::Basecamp => vec![
                TrackerProject {
                    id: "2085958499".to_owned(),
                    name: "Website".to_owned(),
                    lists: vec![
                        TrackerList {
                            id: "1".to_owned(),
                            name: "Bugs".to_owned(),
                        },
                        TrackerList {
                            id: "2".to_owned(),
                            name: "Launch".to_owned(),
                        },
                    ],
                },
                TrackerProject {
                    id: "2085958500".to_owned(),
                    name: "Mobile app".to_owned(),
                    lists: Vec::new(),
                },
            ],
            Tracker::Jira => vec![TrackerProject {
                id: "WEB".to_owned(),
                name: "Web platform".to_owned(),
                lists: Vec::new(),
            }],
        }
    }

    /// The project `herder`'s settings: a Basecamp list and a Jira project with its own JQL.
    pub fn settings(project_id: &ProjectId) -> ProjectTaskSettings {
        ProjectTaskSettings {
            sources: vec![
                TaskSource {
                    tracker: Tracker::Basecamp,
                    tracker_project: "2085958499".to_owned(),
                    name: "Website".to_owned(),
                    filter: Some("1".to_owned()),
                    filter_name: Some("Bugs".to_owned()),
                },
                TaskSource {
                    tracker: Tracker::Jira,
                    tracker_project: "WEB".to_owned(),
                    name: "Web platform".to_owned(),
                    filter: Some("labels = agent".to_owned()),
                    filter_name: None,
                },
            ],
            ..ProjectTaskSettings::new(project_id.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tracker_stands_by_its_switch_and_connections() {
        let on = fixtures::integration(Tracker::Basecamp, true);
        assert_eq!(HubTracker::stands(&on), HubTracker::On);
        assert_eq!(
            HubTracker::stands(&fixtures::integration(Tracker::Basecamp, false)),
            HubTracker::Off
        );
        let jira = fixtures::integration(Tracker::Jira, true);
        assert_eq!(
            HubTracker::stands(&jira).label(),
            "On · No project connection"
        );
        let mut failing = on.clone();
        failing.error = Some("timed out".to_owned());
        assert_eq!(
            HubTracker::stands(&failing).label(),
            "On · Last check failed"
        );
        let mut refused = on;
        if let Some(connection) = refused.project_connection.as_mut() {
            connection.error = Some("refresh refused".to_owned());
        }
        assert_eq!(HubTracker::stands(&refused).label(), "On · Connect again");
        assert_eq!(HubTracker::stands(&refused).tone(), Some(Tone::Warning));
    }

    #[test]
    fn a_connection_says_where_and_how_or_why_to_connect_again() {
        let mut connection =
            fixtures::connection("herder", "acme.atlassian.net", ConnectionMethod::ApiToken);
        let (words, tone) = connection_words(&connection);
        assert!(
            words.starts_with("acme.atlassian.net · API token · since "),
            "{words}"
        );
        assert_eq!(tone, Tone::Success);
        connection.error = Some("the token was revoked".to_owned());
        assert_eq!(
            connection_words(&connection),
            (
                "Connect again: the token was revoked".to_owned(),
                Tone::Danger
            )
        );
    }

    #[test]
    fn the_callback_is_the_public_url_and_its_path() {
        assert_eq!(
            callback_url("https://hub.example.com/"),
            "https://hub.example.com/trackers/callback"
        );
        assert_eq!(
            app_secrets(Tracker::Jira),
            ("JIRA_CLIENT_ID", "JIRA_CLIENT_SECRET")
        );
    }

    #[test]
    fn a_source_keeps_a_list_or_a_jql_other_than_the_default() {
        let basecamp = &fixtures::projects(Tracker::Basecamp)[0];
        let whole = source_of(Tracker::Basecamp, basecamp, None, "ignored");
        assert_eq!((whole.filter, whole.filter_name), (None, None));
        let bugs = source_of(Tracker::Basecamp, basecamp, basecamp.lists.first(), "");
        assert_eq!(bugs.filter.as_deref(), Some("1"));
        assert_eq!(
            source_words(&bugs),
            (
                "Basecamp · Website".to_owned(),
                "To-dos assigned to herder in Bugs".to_owned()
            )
        );
        let web = &fixtures::projects(Tracker::Jira)[0];
        let default = source_of(Tracker::Jira, web, None, DEFAULT_JIRA_JQL);
        assert_eq!(default.filter, None);
        assert_eq!(source_words(&default).1, DEFAULT_JIRA_JQL);
        let own = source_of(Tracker::Jira, web, None, " labels = agent ");
        assert_eq!(own.filter.as_deref(), Some("labels = agent"));
    }

    #[test]
    fn the_default_template_is_kept_as_none() {
        assert_eq!(template_of(DEFAULT_TASK_TEMPLATE), None);
        assert_eq!(template_of("  "), None);
        assert_eq!(template_of("Do {title}"), Some("Do {title}".to_owned()));
    }
}
