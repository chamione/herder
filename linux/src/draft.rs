//! A new session's empty chat, as the Mac's `DraftSessionView`: what it asks, the prompt with
//! the model preselected, and under it where it runs, the account it signs in with and the
//! permission mode. The first message creates the session, which opens in its place.
//!
//! With a connected hub, a project's draft runs on **Best machine** unless another machine is
//! picked: the hub picks one of the person's 24/7 machines, or any of theirs while none is
//! marked (`place_session`, `docs/specs/personal-agent.md`, It runs on the best machine), on
//! any account of the provider there. The draft then follows the request in the hub's
//! `placements`, saying why it waits, with Cancel, or where it starts, and opens the session
//! once placed. A request of yours still waiting for the project shows again when its draft
//! opens.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    Account, AccountId, CommandBody, CommandResult, HostId, PermissionMode, Placement,
    PlacementSpec, PlacementState, ProjectId, Provider,
};

use crate::integrations::mode_label;
use crate::lists::SessionKey;
use crate::session::{mode_description, mode_name};
use crate::session_view::Sender;
use crate::skill_picker::SkillPicker;
use crate::transcript::{hbox, vbox};

/// Where a new session runs: a project on a machine, or a chat on one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub host_id: HostId,
    /// The project; `None` for a chat.
    pub project_id: Option<ProjectId>,
}

/// The permission modes, in the menu's order.
const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AutoEdit,
    PermissionMode::FullAccess,
];

/// A provider's name, as the menus say it.
pub fn provider_name(provider: &Provider) -> String {
    match provider.as_str() {
        "claude" => "Claude".to_owned(),
        "codex" => "Codex".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "cursor" => "Cursor".to_owned(),
        "grok" => "Grok".to_owned(),
        "opencode" => "OpenCode".to_owned(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// The model a new session of `provider` starts on, as the Mac's catalog picks it; empty for
/// the provider's own default.
pub fn default_model(provider: &Provider) -> &'static str {
    match provider.as_str() {
        "claude" => "claude-opus-5-6",
        "cursor" => "auto",
        _ => "",
    }
}

/// The provider new sessions start on: the project's default account's, else Claude when the
/// machine has a Claude account, else the first there is.
pub fn default_provider(machine: &Machine, project_id: Option<&ProjectId>) -> Option<Provider> {
    let preferred = project_id
        .and_then(|id| machine.projects.iter().find(|p| p.project_id == *id))
        .and_then(|p| p.default_account.as_ref());
    if let Some(account) = machine
        .accounts
        .iter()
        .find(|a| Some(&a.account_id) == preferred)
    {
        return Some(account.provider.clone());
    }
    if machine
        .accounts
        .iter()
        .any(|a| a.provider.as_str() == "claude")
    {
        return machine
            .accounts
            .iter()
            .find(|a| a.provider.as_str() == "claude")
            .map(|a| a.provider.clone());
    }
    machine.accounts.first().map(|a| a.provider.clone())
}

/// The account a new session runs on, so nobody has to pick one: the project's default
/// account when it fits the provider, else, as the machine itself picks, Hub, then one of the
/// hub's logins, before the machine's own accounts, a fallback-only one only once every other is
/// used up, and of those the one with the most room left.
pub fn default_account<'a>(
    machine: &'a Machine,
    project_id: Option<&ProjectId>,
    provider: Option<&Provider>,
) -> Option<&'a Account> {
    let preferred = project_id
        .and_then(|id| machine.projects.iter().find(|p| p.project_id == *id))
        .and_then(|p| p.default_account.as_ref());
    let fits = |a: &&Account| provider.is_none_or(|p| a.provider == *p);
    if let Some(account) = machine
        .accounts
        .iter()
        .filter(fits)
        .find(|a| Some(&a.account_id) == preferred)
    {
        return Some(account);
    }
    let busiest = |a: &Account| {
        a.usage
            .iter()
            .map(|w| w.used_percent)
            .fold(0.0_f64, f64::max)
    };
    let candidates: Vec<&Account> = machine.accounts.iter().filter(fits).collect();
    let open: Vec<&Account> = candidates
        .iter()
        .copied()
        .filter(|a| busiest(a) < 100.0)
        .collect();
    let pool = if open.is_empty() { candidates } else { open };
    // Hub, then the hub's logins, then the machine's own.
    let rank = |a: &Account| {
        let from = if a.hub_proxy {
            0
        } else if a.hub_login.is_some() {
            1
        } else {
            2
        };
        (from, a.fallback)
    };
    pool.into_iter().min_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then(busiest(a).total_cmp(&busiest(b)))
    })
}

/// Who `account` is signed in as: its email, else its label or its hub login's name when
/// that reads as an email (the hub names a login `<provider>-<email>.json`).
fn person(account: &Account) -> Option<String> {
    let email_like = |text: &str| {
        let text = text.trim();
        let (user, domain) = text.split_once('@')?;
        (!user.is_empty() && domain.contains('.') && !domain.contains('@') && !text.contains(' '))
            .then(|| text.to_lowercase())
    };
    let hub = account.hub_login.as_deref().and_then(|name| {
        let stem = name.strip_suffix(".json").unwrap_or(name);
        let prefix = format!("{}-", account.provider.as_str());
        email_like(stem.strip_prefix(&prefix).unwrap_or(stem))
    });
    account
        .email
        .as_deref()
        .and_then(email_like)
        .or_else(|| email_like(&account.label))
        .or(hub)
}

/// Whether `account` runs on an API server's key the owner set up, not on a login.
fn on_api_key(account: &Account) -> bool {
    account.endpoint.is_some() && account.hub_login.is_none()
}

/// What an account's row says: its email, else its label; "API key" after one on an API
/// server's key.
pub fn account_title(account: &Account) -> String {
    // A session on Hub runs on whichever login the proxy picks, which the machine cannot tell.
    if account.hub_proxy {
        return "Hub".to_owned();
    }
    let name = account
        .email
        .clone()
        .or_else(|| person(account))
        .unwrap_or_else(|| account.label.clone());
    if on_api_key(account) {
        format!("{name} · API key")
    } else {
        name
    }
}

/// One provider's rows of the account menu: Hub first when the machine has it, then the
/// machine's own, with the hub's logins apart, under "Use a specific account", to pin one;
/// without Hub, every row is a top one.
pub struct AccountGroup<'a> {
    pub provider: &'a Provider,
    pub top: Vec<&'a Account>,
    pub logins: Vec<&'a Account>,
}

/// `rows`, as [`account_rows`] orders them, in a group per provider.
pub fn account_groups<'a>(rows: &[&'a Account]) -> Vec<AccountGroup<'a>> {
    let mut groups: Vec<AccountGroup<'a>> = Vec::new();
    for row in rows {
        match groups.iter_mut().find(|g| *g.provider == row.provider) {
            Some(group) => group.top.push(row),
            None => groups.push(AccountGroup {
                provider: &row.provider,
                top: vec![row],
                logins: Vec::new(),
            }),
        }
    }
    for group in &mut groups {
        if group.top.iter().any(|a| a.hub_proxy) {
            let (logins, mut top): (Vec<&Account>, Vec<&Account>) =
                group.top.iter().partition(|a| a.hub_login.is_some());
            top.sort_by_key(|a| !a.hub_proxy);
            group.top = top;
            group.logins = logins;
        }
    }
    groups
}

/// Under Hub: "3 accounts · picks one with room".
pub fn hub_subtitle(logins: usize) -> String {
    let accounts = if logins == 1 {
        "1 account".to_owned()
    } else {
        format!("{logins} accounts")
    };
    format!("{accounts} · picks one with room")
}

/// A machine's accounts as the menu lists them, one per login, grouped by provider in the
/// order each first comes: a machine's own login and a hub login signed in as the same email
/// are one, the `current` one, else the one not signed out there, else the first.
pub fn account_rows<'a>(accounts: &'a [Account], current: Option<&AccountId>) -> Vec<&'a Account> {
    let login = |a: &Account| match person(a) {
        Some(who) if !on_api_key(a) => format!("{}/{who}", a.provider.as_str()),
        _ => a.account_id.as_str().to_owned(),
    };
    let mut rows: Vec<(String, &Account)> = Vec::new();
    for account in accounts {
        let key = login(account);
        match rows.iter_mut().find(|(k, _)| *k == key) {
            None => rows.push((key, account)),
            Some((_, held)) => {
                let keep = Some(&held.account_id) == current;
                if !keep
                    && (Some(&account.account_id) == current
                        || held.needs_login.is_some() && account.needs_login.is_none())
                {
                    *held = account;
                }
            }
        }
    }
    let mut providers: Vec<&Provider> = Vec::new();
    for (_, row) in &rows {
        if !providers.contains(&&row.provider) {
            providers.push(&row.provider);
        }
    }
    providers
        .into_iter()
        .flat_map(|p| {
            rows.iter()
                .filter(move |(_, a)| a.provider == *p)
                .map(|(_, a)| *a)
        })
        .collect()
}

/// What the page holds while a draft is shown.
#[derive(Default)]
struct State {
    draft: Option<Draft>,
    machines: Vec<Machine>,
    provider: Option<Provider>,
    model: String,
    /// The account picked in the menu; while it is not the provider's on this machine, the
    /// default account starts the session.
    account: Option<AccountId>,
    mode: Option<PermissionMode>,
    /// The first message while the session is being created.
    starting: Option<String>,
    /// The hub picks the machine, the default for a project's draft while a hub is connected;
    /// the draft's machine still sets the menus' defaults.
    best: bool,
    /// On the best machine, the request once the hub took it, as its `placements` last said.
    placement: Option<Placement>,
    sender: Option<Sender>,
    /// Opens the session once created.
    opened: Option<Rc<dyn Fn(SessionKey)>>,
    /// Picks another project, from the heading.
    repick: Option<Rc<dyn Fn()>>,
}

/// The draft's page and the widgets it redraws. Cheap to clone.
// screen: draft-session
#[derive(Clone)]
pub struct DraftPage {
    page: adw::NavigationPage,
    heading: gtk::Box,
    starting: gtk::Box,
    starting_text: gtk::Label,
    starting_line: gtk::Label,
    starting_spinner: gtk::Spinner,
    /// Cancels a request for the best machine still waiting.
    cancel: gtk::Button,
    composer: gtk::Box,
    text: gtk::TextView,
    placeholder: gtk::Label,
    model: gtk::MenuButton,
    model_entry: gtk::Entry,
    mode: gtk::MenuButton,
    machine: gtk::MenuButton,
    account: gtk::MenuButton,
    worktree: gtk::Box,
    branch: gtk::Box,
    error: gtk::Label,
    actions: gio::SimpleActionGroup,
    skills: SkillPicker,
    state: Rc<RefCell<State>>,
}

impl DraftPage {
    pub fn new() -> Self {
        let state: Rc<RefCell<State>> = Rc::default();
        let heading = vbox(2);
        heading.set_halign(gtk::Align::Center);
        heading.add_css_class("draft-heading");

        let starting_text = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["user-message"])
            .halign(gtk::Align::End)
            .build();
        let starting_line = gtk::Label::builder()
            .wrap(true)
            .css_classes(["dim-label"])
            .build();
        let starting_spinner = gtk::Spinner::builder().spinning(true).build();
        let cancel = gtk::Button::builder()
            .label("Cancel")
            .css_classes(["pill"])
            .visible(false)
            .build();
        let starting_row = hbox(8);
        starting_row.set_halign(gtk::Align::End);
        starting_row.append(&starting_spinner);
        starting_row.append(&starting_line);
        starting_row.append(&cancel);
        let starting = vbox(10);
        starting.append(&starting_text);
        starting.append(&starting_row);
        starting.set_visible(false);

        let text = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(6)
            .bottom_margin(6)
            .left_margin(8)
            .right_margin(8)
            .build();
        let placeholder = gtk::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .can_target(false)
            .css_classes(["placeholder"])
            .build();
        let editor = gtk::Overlay::builder().child(&text).build();
        editor.add_overlay(&placeholder);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .min_content_height(72)
            .max_content_height(220)
            .child(&editor)
            .build();

        let model_entry = gtk::Entry::builder()
            .placeholder_text("Model, in the provider's naming")
            .build();
        let model_box = vbox(6);
        model_box.add_css_class("picker");
        model_box.append(
            &gtk::Label::builder()
                .label("Model · empty for the provider's default")
                .xalign(0.0)
                .css_classes(["picker-heading"])
                .build(),
        );
        model_box.append(&model_entry);
        let model = gtk::MenuButton::builder()
            .css_classes(["flat", "control"])
            .popover(&gtk::Popover::builder().child(&model_box).build())
            .tooltip_text("The model it starts on")
            .build();
        let mode = gtk::MenuButton::builder()
            .css_classes(["flat", "control"])
            .tooltip_text("What the agent may do without asking")
            .build();
        let send = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .tooltip_text("Start (Enter)")
            .css_classes(["circular", "suggested-action"])
            .valign(gtk::Align::Center)
            .build();
        let controls = hbox(4);
        controls.append(&model);
        controls.append(&gtk::Box::builder().hexpand(true).build());
        controls.append(&send);
        let composer = vbox(4);
        composer.add_css_class("composer");
        let skills_of = Rc::clone(&state);
        let skills = SkillPicker::new(
            &text,
            Rc::new(move || {
                let state = skills_of.borrow();
                let Some(draft) = &state.draft else {
                    return Vec::new();
                };
                let Some(machine) = state.machines.iter().find(|m| m.host_id == draft.host_id)
                else {
                    return Vec::new();
                };
                let account = current_account(&state, machine).map(|a| a.account_id.clone());
                crate::skill_picker::for_draft(machine, account.as_ref())
            }),
        );
        composer.append(skills.widget());
        composer.append(&scroller);
        composer.append(&controls);

        let machine = gtk::MenuButton::builder()
            .css_classes(["flat", "control"])
            .tooltip_text("Where it runs")
            .build();
        let account = gtk::MenuButton::builder()
            .css_classes(["flat", "control"])
            .tooltip_text("The account it signs in with")
            .build();
        let labelled = |icon: &str, label: &str| {
            let row = hbox(6);
            row.add_css_class("dim-label");
            row.append(&gtk::Image::from_icon_name(icon));
            row.append(
                &gtk::Label::builder()
                    .label(label)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build(),
            );
            row
        };
        // A chat works in a folder of its own, with nothing to branch from.
        let worktree = labelled("folder-new-symbolic", "New worktree");
        let branch = labelled("media-playlist-shuffle-symbolic", "From the default branch");
        let footer = hbox(8);
        footer.add_css_class("draft-footer");
        footer.append(&machine);
        footer.append(&account);
        // Set once and left, the mode sits down here rather than taking the prompt row's width
        // from the model's name.
        footer.append(&mode);
        footer.append(&worktree);
        footer.append(&gtk::Box::builder().hexpand(true).build());
        footer.append(&branch);

        let error = gtk::Label::builder()
            .wrap(true)
            .css_classes(["error"])
            .visible(false)
            .build();
        let column = vbox(28);
        column.set_valign(gtk::Align::Center);
        column.set_vexpand(true);
        column.append(&heading);
        column.append(&starting);
        let prompt = vbox(6);
        prompt.append(&composer);
        prompt.append(&footer);
        column.append(&prompt);
        column.append(&error);
        let clamp = adw::Clamp::builder()
            .maximum_size(760)
            .tightening_threshold(600)
            .child(&column)
            .margin_start(24)
            .margin_end(24)
            .build();
        let header = adw::HeaderBar::builder().show_title(false).build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&clamp));
        let page = adw::NavigationPage::builder()
            .title("New session")
            .tag("draft")
            .child(&view)
            .build();
        let actions = gio::SimpleActionGroup::new();
        page.insert_action_group("draft", Some(&actions));

        let this = Self {
            page,
            heading,
            starting,
            starting_text,
            starting_line,
            starting_spinner,
            cancel,
            composer,
            text,
            placeholder,
            model,
            model_entry,
            mode,
            machine,
            account,
            worktree,
            branch,
            error,
            actions,
            skills,
            state,
        };
        this.wire(&send);
        this
    }

    pub fn page(&self) -> &adw::NavigationPage {
        &self.page
    }

    pub fn set_sender(&self, sender: Sender) {
        self.state.borrow_mut().sender = Some(sender);
    }

    /// Where a created session goes: the window opens it.
    pub fn set_opened(&self, opened: Rc<dyn Fn(SessionKey)>) {
        self.state.borrow_mut().opened = Some(opened);
    }

    /// What the heading's project button does: picks another project.
    pub fn set_repick(&self, repick: Rc<dyn Fn()>) {
        self.state.borrow_mut().repick = Some(repick);
    }

    /// Shows `draft`, with its machine's default provider, model, account and mode; the
    /// prompt typed so far stays.
    pub fn show(&self, draft: Draft, machines: &[Machine]) {
        {
            let mut state = self.state.borrow_mut();
            state.machines = machines.to_vec();
            state.starting = None;
            state.account = None;
            // A request of yours still waiting for the project is picked up again.
            state.placement = waiting_for(machines, draft.project_id.as_ref()).cloned();
            // Best machine is the default while a hub is connected; picking a machine leaves it.
            state.best = true;
            let machine = machines.iter().find(|m| m.host_id == draft.host_id);
            state.provider = machine.and_then(|m| default_provider(m, draft.project_id.as_ref()));
            state.model = state
                .provider
                .as_ref()
                .map(|p| default_model(p).to_owned())
                .unwrap_or_default();
            state.mode = Some(
                machine
                    .and_then(|m| {
                        m.projects
                            .iter()
                            .find(|p| Some(&p.project_id) == draft.project_id.as_ref())
                    })
                    .and_then(|p| p.default_permission_mode)
                    .unwrap_or(PermissionMode::FullAccess),
            );
            state.draft = Some(draft);
        }
        self.error.set_visible(false);
        self.redraw();
        self.show_placement();
        let text = self.text.clone();
        glib::idle_add_local_once(move || {
            text.grab_focus();
        });
    }

    /// Keeps the machines current while the draft shows.
    pub fn show_machines(&self, machines: &[Machine]) {
        if self.state.borrow().draft.is_none() {
            return;
        }
        {
            let mut state = self.state.borrow_mut();
            state.machines = machines.to_vec();
            // A machine's accounts can come after the draft opens: a hub's logins do once the
            // machine has fetched them from its hub, so a machine just set up has none at first.
            settle_provider(&mut state);
        }
        self.redraw();
        self.follow();
    }

    /// Takes in where the draft's request stands from its hub's `placements`; once placed,
    /// opens the session.
    fn follow(&self) {
        let placed = {
            let mut state = self.state.borrow_mut();
            let Some(asked) = state.placement.clone() else {
                return;
            };
            let latest = hub(&state.machines)
                .into_iter()
                .flat_map(|hub| &hub.placements)
                .find(|p| p.placement_id == asked.placement_id)
                .cloned();
            if let Some(latest) = latest {
                state.placement = Some(latest);
            }
            match state.placement.as_ref().map(|p| &p.state) {
                Some(PlacementState::Placed {
                    host_id,
                    session_id,
                }) => Some(SessionKey {
                    host_id: through(&state.machines, host_id),
                    session_id: session_id.clone(),
                }),
                _ => None,
            }
        };
        let Some(key) = placed else {
            self.show_placement();
            return;
        };
        let opened = {
            let mut state = self.state.borrow_mut();
            state.placement = None;
            state.starting = None;
            state.draft = None;
            state.opened.clone()
        };
        self.show_placement();
        if let Some(opened) = opened {
            opened(key);
        }
    }

    /// Shows the request for the best machine where it stands: asked, waiting and why, or
    /// starting on a machine; the heading and the prompt again once there is none.
    fn show_placement(&self) {
        let state = self.state.borrow();
        let Some(placement) = &state.placement else {
            if state.starting.is_none() {
                self.starting.set_visible(false);
                self.heading.set_visible(true);
                self.composer.set_sensitive(true);
            }
            self.cancel.set_visible(false);
            return;
        };
        let (line, waiting) = match &placement.state {
            PlacementState::Waiting { message, .. } => (format!("Waiting: {message}"), true),
            PlacementState::Starting { host_id } | PlacementState::Placed { host_id, .. } => (
                format!(
                    "Starting a session on {}…",
                    host_name(&state.machines, host_id)
                ),
                false,
            ),
        };
        let prompt = state.starting.clone().unwrap_or_default();
        drop(state);
        self.starting_text.set_label(&prompt);
        self.starting_text.set_visible(!prompt.is_empty());
        self.starting_line.set_label(&line);
        self.starting_spinner.set_visible(!waiting);
        self.cancel.set_visible(waiting);
        self.starting.set_visible(true);
        self.heading.set_visible(false);
        self.composer.set_sensitive(false);
    }

    /// Stops waiting for a machine: the prompt comes back to send again.
    fn cancel_placement(&self) {
        let (hub, placement_id, sender) = {
            let state = self.state.borrow();
            let Some(placement) = &state.placement else {
                return;
            };
            let (Some(hub), Some(sender)) = (hub(&state.machines), state.sender.clone()) else {
                return;
            };
            (hub.host_id.clone(), placement.placement_id.clone(), sender)
        };
        self.cancel.set_sensitive(false);
        let page = self.clone();
        glib::spawn_future_local(async move {
            let cancelled = sender(hub, CommandBody::CancelPlacement { placement_id }).await;
            page.cancel.set_sensitive(true);
            if let Err(message) = cancelled {
                page.show_error(Some(&message));
                return;
            }
            let prompt = {
                let mut state = page.state.borrow_mut();
                state.placement = None;
                state.starting.take()
            };
            if let Some(prompt) = prompt {
                page.text.buffer().set_text(&prompt);
            }
            page.show_error(None);
            page.show_placement();
        });
    }

    fn wire(&self, send: &gtk::Button) {
        let page = self.clone();
        send.connect_clicked(move |_| page.start());
        let page = self.clone();
        self.cancel
            .connect_clicked(move |_| page.cancel_placement());
        let best = gio::SimpleAction::new("best", None);
        let page = self.clone();
        best.connect_activate(move |_, _| {
            page.state.borrow_mut().best = true;
            page.redraw();
        });
        self.actions.add_action(&best);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let page = self.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            if !enter
                || modifiers.intersects(gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK)
            {
                return glib::Propagation::Proceed;
            }
            // Enter picks the skill a `$` mention offers first.
            if page.skills.is_open() {
                return page.skills.key(key, modifiers);
            }
            page.start();
            glib::Propagation::Stop
        });
        self.text.add_controller(keys);
        let placeholder = self.placeholder.clone();
        self.text.buffer().connect_changed(move |buffer| {
            placeholder.set_visible(buffer.char_count() == 0);
        });
        let page = self.clone();
        self.model_entry.connect_changed(move |entry| {
            page.state.borrow_mut().model = entry.text().trim().to_owned();
            page.redraw_model();
        });
        let page = self.clone();
        self.model_entry
            .connect_activate(move |_| page.model.popdown());

        let picked = |name: &str, act: fn(&DraftPage, String)| {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let page = self.clone();
            action.connect_activate(move |_, value| {
                if let Some(value) = value.and_then(|v| v.get::<String>()) {
                    act(&page, value);
                    page.redraw();
                }
            });
            self.actions.add_action(&action);
        };
        picked("machine", |page, host| {
            let mut state = page.state.borrow_mut();
            let host_id = HostId::new(host);
            let Some(draft) = state.draft.as_mut() else {
                return;
            };
            draft.host_id = host_id;
            state.best = false;
            settle_provider(&mut state);
        });
        picked("account", |page, id| {
            let mut state = page.state.borrow_mut();
            let id = AccountId::new(id);
            let provider = state
                .machines
                .iter()
                .flat_map(|m| &m.accounts)
                .find(|a| a.account_id == id)
                .map(|a| a.provider.clone());
            // Another provider's account switches to that provider's default model.
            if provider.is_some() && provider != state.provider {
                state.model = provider
                    .as_ref()
                    .map(|p| default_model(p).to_owned())
                    .unwrap_or_default();
                state.provider = provider;
            }
            state.account = Some(id);
        });
        picked("mode", |page, name| {
            page.state.borrow_mut().mode = MODES.into_iter().find(|mode| mode_name(*mode) == name);
        });
    }

    /// Redraws the heading, the menus and the footer from the state.
    fn redraw(&self) {
        let state = self.state.borrow();
        let Some(draft) = state.draft.clone() else {
            return;
        };
        let machine = state.machines.iter().find(|m| m.host_id == draft.host_id);
        let machine_name = machine.map(|m| m.name.clone()).unwrap_or_default();
        let place = machine
            .and_then(|m| {
                m.projects
                    .iter()
                    .find(|p| Some(&p.project_id) == draft.project_id.as_ref())
            })
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let chat = draft.project_id.is_none();
        let best = on_best(&state);
        let machine_name = if best {
            "Best machine".to_owned()
        } else {
            machine_name
        };

        // What it asks, with where it runs as a button that picks another project.
        while let Some(child) = self.heading.first_child() {
            self.heading.remove(&child);
        }
        if chat {
            self.heading.append(
                &gtk::Label::builder()
                    .label("Ask anything")
                    .css_classes(["title-2"])
                    .build(),
            );
        } else {
            self.heading.append(
                &gtk::Label::builder()
                    .label("What should we build in")
                    .css_classes(["title-2"])
                    .build(),
            );
            let project = hbox(8);
            project.append(
                &gtk::Label::builder()
                    .label(if best {
                        place.clone()
                    } else {
                        format!("{machine_name}/{place}")
                    })
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .css_classes(["title-2"])
                    .build(),
            );
            project.append(&gtk::Image::from_icon_name("pan-down-symbolic"));
            let button = gtk::Button::builder()
                .child(&project)
                .tooltip_text("Start in another project")
                .css_classes(["flat", "draft-project"])
                .build();
            let repick = state.repick.clone();
            button.connect_clicked(move |_| {
                if let Some(repick) = &repick {
                    repick();
                }
            });
            let ask = hbox(2);
            ask.set_halign(gtk::Align::Center);
            ask.append(&button);
            ask.append(
                &gtk::Label::builder()
                    .label("?")
                    .css_classes(["title-2"])
                    .build(),
            );
            self.heading.append(&ask);
        }
        self.placeholder.set_label(if chat {
            "Ask anything"
        } else {
            "Ask for changes, or describe what to build"
        });
        self.worktree.set_visible(!chat);
        self.branch.set_visible(!chat);

        // Where it runs: the connected machines with the project, or any for a chat.
        let runs: Vec<&Machine> = state
            .machines
            .iter()
            .filter(|m| {
                m.connection == ConnectionState::Connected
                    && m.hosts.is_empty()
                    && draft
                        .project_id
                        .as_ref()
                        .is_none_or(|id| m.projects.iter().any(|p| p.project_id == *id))
            })
            .collect();
        let menu = gio::Menu::new();
        let machines = gio::Menu::new();
        for m in &runs {
            machines.append(
                Some(&m.name),
                Some(&gio::Action::print_detailed_name(
                    "draft.machine",
                    Some(&m.host_id.as_str().to_variant()),
                )),
            );
        }
        // A project's session can leave the machine to its hub.
        if hub(&state.machines).is_some() && !chat {
            let item = gio::MenuItem::new(Some("Best machine"), Some("draft.best"));
            item.set_attribute_value("description", Some(&BEST_DETAIL.to_variant()));
            let first = gio::Menu::new();
            first.append_item(&item);
            menu.append_section(None, &first);
        }
        menu.append_section(None, &machines);
        self.machine.set_menu_model(Some(&menu));
        self.machine
            .set_child(Some(&control_label("computer-symbolic", &machine_name)));

        let account = machine.and_then(|m| current_account(&state, m));
        // One section per provider, under its name; a line under them when a session has
        // another account to move to at a limit.
        let menu = gio::Menu::new();
        let rows = account_rows(
            machine.map(|m| m.accounts.as_slice()).unwrap_or_default(),
            account.map(|a| &a.account_id),
        );
        let groups = account_groups(&rows);
        // Hub's logins are the proxy's to rotate, not the menu's.
        let rotates = groups.iter().any(|g| g.top.len() > 1);
        let item = |a: &Account| {
            let title = if a.hub_proxy {
                format!(
                    "Hub · {}",
                    hub_subtitle(
                        rows.iter()
                            .filter(|r| r.hub_login.is_some() && r.provider == a.provider)
                            .count()
                    )
                )
            } else {
                account_title(a)
            };
            gio::MenuItem::new(
                Some(&title),
                Some(&gio::Action::print_detailed_name(
                    "draft.account",
                    Some(&a.account_id.as_str().to_variant()),
                )),
            )
        };
        for group in &groups {
            let section = gio::Menu::new();
            for a in &group.top {
                section.append_item(&item(a));
            }
            if !group.logins.is_empty() {
                let logins = gio::Menu::new();
                for a in &group.logins {
                    logins.append_item(&item(a));
                }
                section.append_submenu(Some("Use a specific account"), &logins);
            }
            menu.append_section(Some(&provider_name(group.provider)), &section);
        }
        if rotates {
            let caption = gio::Menu::new();
            caption.append(
                Some("If an account hits its limit, the session moves to the next."),
                None,
            );
            menu.append_section(None, &caption);
        }
        self.account.set_menu_model(Some(&menu));
        // On the best machine, the machine picked starts it on one of its accounts.
        let account_label = match (best, &state.provider) {
            (true, Some(provider)) => format!("Any {} account", provider_name(provider)),
            _ => account.map_or_else(|| "No account".to_owned(), account_title),
        };
        self.account.set_child(Some(&control_label(
            "avatar-default-symbolic",
            &account_label,
        )));

        let menu = gio::Menu::new();
        for mode in MODES {
            let item = gio::MenuItem::new(
                Some(mode_label(mode)),
                Some(&gio::Action::print_detailed_name(
                    "draft.mode",
                    Some(&mode_name(mode).to_variant()),
                )),
            );
            item.set_attribute_value("description", Some(&mode_description(mode).to_variant()));
            menu.append_item(&item);
        }
        self.mode.set_menu_model(Some(&menu));
        let mode = state.mode.unwrap_or(PermissionMode::FullAccess);
        self.mode.set_child(Some(&control_label(
            "changes-prevent-symbolic",
            mode_label(mode),
        )));
        self.mode.set_tooltip_text(Some(mode_description(mode)));
        drop(state);
        self.redraw_model();
    }

    fn redraw_model(&self) {
        let (label, model) = {
            let state = self.state.borrow();
            let label = if state.model.is_empty() {
                format!(
                    "{} default",
                    state
                        .provider
                        .as_ref()
                        .map(provider_name)
                        .unwrap_or_default()
                )
            } else {
                state.model.clone()
            };
            (label, state.model.clone())
        };
        self.model.set_label(label.trim());
        if !self.model_entry.has_focus() && self.model_entry.text() != model {
            self.model_entry.set_text(&model);
        }
    }

    fn prompt(&self) -> String {
        let buffer = self.text.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    fn show_error(&self, error: Option<&str>) {
        self.error.set_label(error.unwrap_or_default());
        self.error.set_visible(error.is_some());
    }

    /// Creates the session and sends it the prompt, showing it starting meanwhile; once
    /// created, the window opens it. A refusal puts the prompt back and says why.
    fn start(&self) {
        let prompt = self.prompt().trim().to_owned();
        if prompt.is_empty() || self.state.borrow().starting.is_some() {
            return;
        }
        if on_best(&self.state.borrow()) {
            return self.place(prompt);
        }
        let (draft, create, sender, machine_name) = {
            let state = self.state.borrow();
            let (Some(draft), Some(sender)) = (state.draft.clone(), state.sender.clone()) else {
                return;
            };
            let machine = state.machines.iter().find(|m| m.host_id == draft.host_id);
            let machine_name =
                machine.map_or_else(|| "This machine".to_owned(), |m| m.name.clone());
            let Some(account) = machine.and_then(|m| current_account(&state, m)) else {
                let error = match state.provider.as_ref().map(provider_name) {
                    Some(provider) => format!("{machine_name} has no {provider} account."),
                    None => format!("{machine_name} has no accounts yet."),
                };
                drop(state);
                self.show_error(Some(&error));
                return;
            };
            let create = CommandBody::CreateSession {
                repo: None,
                project_id: draft.project_id.clone(),
                chat: draft.project_id.is_none(),
                branch: None,
                account_id: Some(account.account_id.clone()),
                provider: Some(account.provider.clone()),
                model: (!state.model.is_empty()).then(|| state.model.clone()),
                permission_mode: state.mode,
                failover_pin: None,
            };
            (draft, create, sender, machine_name)
        };
        self.state.borrow_mut().starting = Some(prompt.clone());
        self.starting_text.set_label(&prompt);
        self.starting_line
            .set_label(&format!("Starting a session on {machine_name}…"));
        self.starting.set_visible(true);
        self.heading.set_visible(false);
        self.composer.set_sensitive(false);
        self.show_error(None);
        self.text.buffer().set_text("");
        let page = self.clone();
        glib::spawn_future_local(async move {
            let created = match sender(draft.host_id.clone(), create).await {
                Ok(CommandResult::SessionCreated { session_id }) => Ok(session_id),
                Ok(_) => Err("The machine did not create a session.".to_owned()),
                Err(message) => Err(message),
            };
            let sent = match created {
                Ok(session_id) => sender(
                    draft.host_id.clone(),
                    CommandBody::SendPrompt {
                        session_id: session_id.clone(),
                        text: prompt.clone(),
                        images: Vec::new(),
                        files: Vec::new(),
                    },
                )
                .await
                .map(|_| session_id),
                Err(message) => Err(message),
            };
            page.state.borrow_mut().starting = None;
            page.starting.set_visible(false);
            page.heading.set_visible(true);
            page.composer.set_sensitive(true);
            match sent {
                Ok(session_id) => {
                    let opened = page.state.borrow().opened.clone();
                    page.state.borrow_mut().draft = None;
                    if let Some(opened) = opened {
                        opened(SessionKey {
                            host_id: draft.host_id,
                            session_id,
                        });
                    }
                }
                Err(message) => {
                    page.text.buffer().set_text(&prompt);
                    page.show_error(Some(&message));
                }
            }
        });
    }

    /// Asks the hub for the session on the best machine, with `prompt` as its first message,
    /// and follows the request; a refusal puts the prompt back and says why.
    fn place(&self, prompt: String) {
        let (hub, spec, sender) = {
            let state = self.state.borrow();
            let (Some(draft), Some(sender)) = (state.draft.clone(), state.sender.clone()) else {
                return;
            };
            let (Some(hub), Some(project_id)) = (hub(&state.machines), draft.project_id) else {
                return;
            };
            let Some(provider) = state.provider.clone() else {
                drop(state);
                self.show_error(Some("No machine has an account to run it on."));
                return;
            };
            let spec = PlacementSpec {
                project_id,
                provider,
                model: (!state.model.is_empty()).then(|| state.model.clone()),
                permission_mode: state.mode,
                needs: Vec::new(),
                prompt: Some(prompt.clone()),
                images: Vec::new(),
                files: Vec::new(),
            };
            (hub.host_id.clone(), spec, sender)
        };
        self.state.borrow_mut().starting = Some(prompt.clone());
        self.starting_text.set_label(&prompt);
        self.starting_text.set_visible(true);
        self.starting_line.set_label("Finding the best machine…");
        self.starting_spinner.set_visible(true);
        self.starting.set_visible(true);
        self.heading.set_visible(false);
        self.composer.set_sensitive(false);
        self.show_error(None);
        self.text.buffer().set_text("");
        let page = self.clone();
        glib::spawn_future_local(async move {
            match sender(hub, CommandBody::PlaceSession { spec }).await {
                Ok(CommandResult::Placement { placement }) => {
                    page.state.borrow_mut().placement = Some(placement);
                    page.follow();
                }
                answer => {
                    let message = match answer {
                        Err(message) => message,
                        Ok(_) => "The hub did not take the request.".to_owned(),
                    };
                    page.state.borrow_mut().starting = None;
                    page.show_placement();
                    page.text.buffer().set_text(&prompt);
                    page.show_error(Some(&message));
                }
            }
        });
    }

    /// Types `text` in the prompt and starts the session, as Enter does.
    #[cfg(test)]
    pub fn start_with(&self, text: &str) {
        self.text.buffer().set_text(text);
        self.start();
    }

    /// The heading's, the menus' and the footer's texts, and the error; while a session
    /// starts, what it says instead of the heading.
    #[cfg(test)]
    pub fn texts(&self) -> Vec<String> {
        let mut texts = if self.starting.get_visible() {
            crate::transcript::texts(self.starting.upcast_ref())
        } else {
            crate::transcript::texts(self.heading.upcast_ref())
        };
        for button in [&self.mode, &self.model, &self.machine, &self.account] {
            texts.extend(crate::transcript::texts(button.upcast_ref()));
        }
        if self.worktree.get_visible() {
            texts.push("New worktree".to_owned());
        }
        if self.error.get_visible() {
            texts.push(self.error.label().to_string());
        }
        texts
    }

    /// Picks Best machine from the machine menu.
    #[cfg(test)]
    pub fn pick_best(&self) {
        self.actions.activate_action("best", None);
    }

    /// Opens the machine menu, for the screenshots; its popover.
    #[cfg(test)]
    pub fn open_machine_menu(&self) -> Option<gtk::Popover> {
        self.machine.popup();
        self.machine.popover()
    }

    /// Cancels the request for the best machine, as its button does.
    #[cfg(test)]
    pub fn cancel(&self) {
        self.cancel.emit_clicked();
    }

    /// Picks `value` from the menu `action`: `machine`, `account` or `mode`.
    #[cfg(test)]
    pub fn pick(&self, action: &str, value: &str) {
        self.actions
            .activate_action(action, Some(&value.to_variant()));
    }
}

/// What the machine menu says under Best machine: where the hub puts it.
pub const BEST_DETAIL: &str = "On your 24/7 machines";

/// Whether the draft runs on the best machine: a project's, picked or by default, while a hub
/// is connected.
fn on_best(state: &State) -> bool {
    state.best
        && state
            .draft
            .as_ref()
            .is_some_and(|draft| draft.project_id.is_some())
        && hub(&state.machines).is_some()
}

/// The connected hub that places sessions on the best machine; the first, with several.
fn hub(machines: &[Machine]) -> Option<&Machine> {
    machines
        .iter()
        .find(|m| !m.hosts.is_empty() && m.connection == ConnectionState::Connected)
}

/// The person's own request for a session in `project` on the best machine, still waiting or
/// starting, as their hub lists it.
fn waiting_for<'a>(machines: &'a [Machine], project: Option<&ProjectId>) -> Option<&'a Placement> {
    let hub = hub(machines)?;
    let project = project?;
    hub.placements.iter().find(|p| {
        p.project_id == *project
            && Some(&p.person_id) == hub.person_id.as_ref()
            && !matches!(p.state, PlacementState::Placed { .. })
    })
}

/// The machine a session on `host_id` opens through: that one when paired with it, else the
/// hub, which lists every host's sessions.
fn through(machines: &[Machine], host_id: &HostId) -> HostId {
    if machines.iter().any(|m| m.host_id == *host_id) {
        return host_id.clone();
    }
    hub(machines).map_or_else(|| host_id.clone(), |hub| hub.host_id.clone())
}

/// A machine's name: a paired one's, else as a hub lists it, else its id.
fn host_name(machines: &[Machine], host_id: &HostId) -> String {
    machines
        .iter()
        .find(|m| m.host_id == *host_id)
        .map(|m| m.name.clone())
        .or_else(|| {
            machines
                .iter()
                .flat_map(|m| &m.hosts)
                .find(|h| h.host_id == *host_id)
                .map(|h| h.host_name.clone())
        })
        .unwrap_or_else(|| host_id.to_string())
}

/// Keeps the draft's provider while its machine has an account of it, else takes the
/// machine's default provider and its default model.
fn settle_provider(state: &mut State) {
    let Some(draft) = state.draft.as_ref() else {
        return;
    };
    let Some(machine) = state.machines.iter().find(|m| m.host_id == draft.host_id) else {
        return;
    };
    let keeps = state
        .provider
        .as_ref()
        .is_some_and(|p| machine.accounts.iter().any(|a| a.provider == *p));
    if !keeps {
        let provider = default_provider(machine, draft.project_id.as_ref());
        state.model = provider
            .as_ref()
            .map(|p| default_model(p).to_owned())
            .unwrap_or_default();
        state.provider = provider;
    }
}

/// The account picked when it is of the provider on `machine`, else the default one.
fn current_account<'a>(state: &State, machine: &'a Machine) -> Option<&'a Account> {
    let project = state.draft.as_ref().and_then(|d| d.project_id.as_ref());
    machine
        .accounts
        .iter()
        .find(|a| {
            Some(&a.account_id) == state.account.as_ref()
                && Some(&a.provider) == state.provider.as_ref()
        })
        .or_else(|| default_account(machine, project, state.provider.as_ref()))
}

/// A footer menu's face: an icon and what it is set to.
fn control_label(icon: &str, text: &str) -> gtk::Box {
    let row = hbox(6);
    row.append(&gtk::Image::from_icon_name(icon));
    row.append(
        &gtk::Label::builder()
            .label(text)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .width_chars(text.chars().count().min(8).try_into().unwrap_or(8))
            .max_width_chars(24)
            .build(),
    );
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str, provider: &str, used: f64, fallback: bool) -> Account {
        serde_json::from_value(serde_json::json!({
            "account_id": id, "provider": provider, "label": id, "fallback": fallback,
            "usage": [{ "window": "five_hour", "used_percent": used }],
        }))
        .expect("an account")
    }

    #[test]
    fn a_draft_starts_on_the_projects_account_else_the_one_with_most_room() {
        let mut machine = crate::lists::tests::machine("h1", "box", Vec::new());
        machine.accounts = vec![
            account("codex", "codex", 10.0, false),
            account("busy", "claude", 80.0, false),
            account("calm", "claude", 20.0, false),
            account("spare", "claude", 0.0, true),
        ];
        let claude = Provider::Claude;
        assert_eq!(default_provider(&machine, None), Some(claude.clone()));
        let picked = default_account(&machine, None, Some(&claude)).map(|a| a.account_id.as_str());
        assert_eq!(picked, Some("calm"));
        let mut project = crate::lists::tests::project("p", "api");
        project.default_account = Some(AccountId::new("codex"));
        machine.projects = vec![project];
        let p = ProjectId::new("p");
        assert_eq!(default_provider(&machine, Some(&p)), Some(Provider::Codex));
        assert_eq!(
            default_account(&machine, Some(&p), Some(&Provider::Codex))
                .map(|a| a.account_id.as_str()),
            Some("codex")
        );
        assert_eq!(default_model(&claude), "claude-opus-5-6");
        assert_eq!(provider_name(&Provider::Opencode), "OpenCode");
        assert_eq!(provider_name(&Provider::Other("amp".to_owned())), "Amp");
    }

    #[test]
    fn a_draft_starts_on_a_hub_login_before_the_machines_own() {
        let mut machine = crate::lists::tests::machine("h1", "box", Vec::new());
        let mut busy_hub = account("vault-work", "claude", 60.0, false);
        busy_hub.hub_login = Some("claude-ada@example.com.json".to_owned());
        let mut spare_hub = account("vault-spare", "claude", 0.0, true);
        spare_hub.hub_login = Some("claude-spare.json".to_owned());
        machine.accounts = vec![
            account("claude-main", "claude", 5.0, false),
            spare_hub,
            busy_hub,
            account("codex", "codex", 10.0, false),
        ];
        let picked = |provider: Provider| {
            default_account(&machine, None, Some(&provider)).map(|a| a.account_id.to_string())
        };
        // The hub's rotating login, though the machine's own has more room.
        assert_eq!(picked(Provider::Claude).as_deref(), Some("vault-work"));
        // The hub has no Codex login: the machine's own.
        assert_eq!(picked(Provider::Codex).as_deref(), Some("codex"));
    }

    #[test]
    fn hub_comes_first_with_the_hubs_logins_apart() {
        let mut machine = crate::lists::tests::machine("h1", "box", Vec::new());
        let mut login = account("vault-work", "claude", 10.0, false);
        login.hub_login = Some("claude-ada@example.com.json".to_owned());
        let mut hub = account("hub-claude", "claude", 0.0, false);
        hub.usage.clear();
        hub.hub_proxy = true;
        hub.endpoint = Some("http://127.0.0.1:1/_".to_owned());
        machine.accounts = vec![
            account("claude-main", "claude", 5.0, false),
            login,
            hub,
            account("codex", "codex", 10.0, false),
        ];
        // A new session starts on Hub, which picks a login with room itself.
        let picked = default_account(&machine, None, Some(&Provider::Claude));
        assert_eq!(picked.map(|a| a.account_id.as_str()), Some("hub-claude"));
        assert_eq!(picked.map(account_title).as_deref(), Some("Hub"));
        let rows = account_rows(&machine.accounts, None);
        let groups = account_groups(&rows);
        let ids = |accounts: &[&Account]| {
            accounts
                .iter()
                .map(|a| a.account_id.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&groups[0].top), ["hub-claude", "claude-main"]);
        assert_eq!(ids(&groups[0].logins), ["vault-work"]);
        // Without Hub, as for Codex, every row is a top one.
        assert_eq!(ids(&groups[1].top), ["codex"]);
        assert!(groups[1].logins.is_empty());
        assert_eq!(hub_subtitle(3), "3 accounts · picks one with room");
        assert_eq!(hub_subtitle(1), "1 account · picks one with room");
    }

    #[test]
    fn the_menu_lists_each_login_once_by_its_email() {
        let mut own = account("claude/ada", "claude", 5.0, false);
        own.email = Some("ada@example.com".to_owned());
        let mut hub = account("vault-work", "claude", 40.0, false);
        hub.label = "Work".to_owned();
        hub.hub_login = Some("claude-ADA@example.com.json".to_owned());
        hub.endpoint = Some("https://cpa.lan:8317".to_owned());
        let mut vault = account("vault", "claude", 0.0, false);
        vault.label = "Vault".to_owned();
        vault.endpoint = Some("https://vault.lan".to_owned());
        let cursor = account("cursor", "cursor", 0.0, false);
        let accounts = vec![own.clone(), cursor, hub, vault];
        let rows = |current: Option<&str>, accounts: &[Account]| {
            account_rows(accounts, current.map(AccountId::new).as_ref())
                .into_iter()
                .map(|a| (a.account_id.as_str().to_owned(), account_title(a)))
                .collect::<Vec<_>>()
        };
        let named = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(id, title)| ((*id).to_owned(), (*title).to_owned()))
                .collect::<Vec<_>>()
        };
        // The hub's login of Ada's email is her own login's row; Claude's rows come first.
        assert_eq!(
            rows(None, &accounts),
            named(&[
                ("claude/ada", "ada@example.com"),
                ("vault", "Vault · API key"),
                ("cursor", "cursor"),
            ])
        );
        assert_eq!(rows(Some("vault-work"), &accounts)[0].0, "vault-work");
        // Signed out here, her own login gives way to the hub's.
        let mut signed_out = accounts.clone();
        signed_out[0] = serde_json::from_value(serde_json::json!({
            "account_id": "claude/ada", "provider": "claude", "label": "claude/ada",
            "email": "ada@example.com", "needs_login": "2026-12-01T00:00:00Z", "usage": [],
        }))
        .expect("an account");
        assert_eq!(
            rows(None, &signed_out)[0],
            ("vault-work".to_owned(), "ada@example.com".to_owned())
        );
    }
}
