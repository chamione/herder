//! The signed-in person's personal agent (`docs/specs/personal-agent.md`), as the Mac's
//! `PersonalAgentRow`, `HelperCard` and `PersonalAgentSection`: pinned at the top of the
//! Board and the chats under its name, its hidden helpers as cards in its transcript that open
//! and promote, and on a hub's page the agent's name and, for owners, the hub's default name
//! and agent prompt.
//!
//! The agent's session is the newest live one a machine lists as the person's agent
//! ([`crate::lists::Lists::agent`]). Its name and why none runs come from the hub, with
//! `get_personal_agent`: asked when the hub connects, whenever the listed agent session
//! changes, and when its settings open.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    CommandBody, CommandResult, HostId, PersonalAgent, Role, SessionHead, SessionId,
};

use crate::children::Progress;
use crate::lists::Task;
use crate::session_view::Sender;
use crate::transcript::{hbox, vbox};

/// The connected hub the person's agent lives on: a machine with hosts that knows this device
/// as a person.
pub fn hub(machines: &[Machine]) -> Option<&Machine> {
    machines.iter().find(|machine| {
        !machine.hosts.is_empty()
            && machine.person_id.is_some()
            && machine.connection == ConnectionState::Connected
    })
}

/// The pinned row's second line: why no agent runs, else what it is about, else what it is
/// doing.
pub fn line(task: Option<&Task>, waiting: Option<&str>) -> String {
    match (task, waiting) {
        (None, Some(waiting)) => format!("Waiting: {waiting}"),
        (Some(task), _) => task
            .summary
            .clone()
            .filter(|summary| !summary.is_empty())
            .unwrap_or_else(|| task.activity.clone()),
        (None, None) => "Starting…".to_owned(),
    }
}

/// The agent pinned at the top of the list, as a card of one row: its name, and
/// [`line`]. The caller opens its session when the row is activated.
// screen: personal-agent-row
pub fn row(name: &str, task: Option<&Task>, waiting: Option<&str>, open: bool) -> gtk::ListBox {
    let card = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["task-card", "personal-agent"])
        .build();
    let row = hbox(10);
    row.add_css_class("task-row");
    let glyph_box = gtk::Box::builder().width_request(18).build();
    let icon = gtk::Image::from_icon_name("avatar-default-symbolic");
    icon.add_css_class("accent");
    glyph_box.append(&icon);
    row.append(&glyph_box);
    let text = vbox(2);
    text.set_hexpand(true);
    let top = hbox(8);
    let title = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .css_classes(["row-title"])
        .build();
    top.append(&title);
    let tag = gtk::Label::new(Some("Your agent"));
    tag.add_css_class("meta");
    top.append(&tag);
    text.append(&top);
    let second = gtk::Label::builder()
        .label(line(task, waiting))
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .css_classes(["activity"])
        .build();
    if task.is_none() {
        second.add_css_class("attention");
    }
    text.append(&second);
    row.append(&text);
    let item = gtk::ListBoxRow::builder()
        .child(&row)
        .activatable(task.is_some())
        .tooltip_text(name)
        .build();
    if open {
        item.add_css_class("open");
    }
    card.append(&item);
    card
}

/// What a helper's card is drawn from beyond its entry: its status, title and summary.
pub fn helper_signature(session_id: &SessionId, heads: &[SessionHead]) -> String {
    let head = heads.iter().find(|head| head.session_id == *session_id);
    format!(
        "{:?} {:?} {:?}",
        head.map(|h| h.status),
        head.and_then(|h| h.title.as_ref()),
        head.and_then(|h| h.summary.as_ref())
    )
}

/// A helper of the person's agent, where its agent started it: its state, title and summary,
/// Open, and Promote, which makes it a session of its own.
// screen: helper-card
pub fn helper_card(
    session_id: &SessionId,
    task: &str,
    heads: &[SessionHead],
    open: &Rc<dyn Fn(SessionId)>,
    promote: &Rc<dyn Fn(SessionId)>,
) -> gtk::Box {
    let head = heads.iter().find(|head| head.session_id == *session_id);
    let state = Progress::of(head);
    let frame = vbox(0);
    frame.add_css_class("children-card");
    frame.add_css_class("helper-card");
    let top = hbox(10);
    top.add_css_class("children-heading");
    let dot = gtk::Label::builder()
        .label("●")
        .css_classes(["child-dot", state.class()])
        .tooltip_text(state.label())
        .build();
    top.append(&dot);
    let texts = vbox(2);
    texts.set_hexpand(true);
    let title = head
        .and_then(|head| head.title.clone())
        .unwrap_or_else(|| task.to_owned());
    texts.append(
        &gtk::Label::builder()
            .label(&title)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build(),
    );
    let line = hbox(5);
    line.add_css_class("caption");
    line.append(&gtk::Label::new(Some("Helper")));
    line.append(&gtk::Label::new(Some("·")));
    let label = gtk::Label::new(Some(state.label()));
    label.add_css_class(state.class());
    line.append(&label);
    texts.append(&line);
    if let Some(summary) = head.and_then(|head| head.summary.as_ref()) {
        texts.append(
            &gtk::Label::builder()
                .label(summary)
                .xalign(0.0)
                .wrap(true)
                .css_classes(["caption", "dim-label"])
                .build(),
        );
    }
    top.append(&texts);
    let buttons = hbox(6);
    buttons.set_valign(gtk::Align::Center);
    let open_button = gtk::Button::with_label("Open");
    let promote_button = gtk::Button::with_label("Promote");
    promote_button.set_tooltip_text(Some("Make it a session of its own, in the session list"));
    for (button, act) in [(&open_button, open), (&promote_button, promote)] {
        let (act, id) = (Rc::clone(act), session_id.clone());
        button.connect_clicked(move |_| act(id.clone()));
        buttons.append(button);
    }
    top.append(&buttons);
    frame.append(&top);
    frame
}

/// The agent's settings on a hub's page: the person's agent's name, and for owners the
/// hub's default name and agent prompt. Built once per page, so what is typed survives the
/// page's redraws. Cheap to clone.
// screen: personal-agent-settings
#[derive(Clone)]
pub struct Settings {
    root: gtk::Box,
    name: adw::EntryRow,
    defaults: adw::PreferencesGroup,
    default_name: adw::EntryRow,
    prompt: gtk::TextView,
    error: gtk::Label,
    state: Rc<RefCell<SettingsState>>,
}

struct SettingsState {
    hub: HostId,
    sender: Option<Sender>,
    /// Told each answer of the hub, so the pinned row says the new name.
    on_agent: Option<Rc<dyn Fn(PersonalAgent)>>,
}

impl Settings {
    pub fn new(
        hub: HostId,
        sender: Option<Sender>,
        on_agent: Option<Rc<dyn Fn(PersonalAgent)>>,
    ) -> Self {
        let root = vbox(18);
        let yours = adw::PreferencesGroup::builder()
            .title("Personal agent")
            .description(
                "Your agent runs your work in herder. Leave the name empty for the hub's default.",
            )
            .build();
        let name = adw::EntryRow::builder()
            .title("Your agent's name")
            .show_apply_button(true)
            .build();
        yours.add(&name);
        root.append(&yours);
        let defaults = adw::PreferencesGroup::builder()
            .title("Every agent on this hub")
            .description("Only owners change these. Every personal agent here gets the prompt.")
            .visible(false)
            .build();
        let default_name = adw::EntryRow::builder().title("Default name").build();
        defaults.add(&default_name);
        let prompt = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(10)
            .right_margin(10)
            .height_request(120)
            .css_classes(["card"])
            .build();
        let prompt_label = gtk::Label::builder()
            .label("Agent prompt")
            .xalign(0.0)
            .margin_top(12)
            .margin_bottom(6)
            .css_classes(["heading"])
            .build();
        let save = gtk::Button::builder()
            .label("Save")
            .halign(gtk::Align::End)
            .margin_top(8)
            .css_classes(["suggested-action"])
            .build();
        let column = vbox(0);
        column.append(&prompt_label);
        column.append(&prompt);
        column.append(&save);
        defaults.add(&column);
        root.append(&defaults);
        let error = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .css_classes(["error"])
            .build();
        root.append(&error);
        let settings = Self {
            root,
            name,
            defaults,
            default_name,
            prompt,
            error,
            state: Rc::new(RefCell::new(SettingsState {
                hub,
                sender,
                on_agent,
            })),
        };
        let page = settings.clone();
        settings.name.connect_apply(move |row| {
            let name = row.text().trim().to_owned();
            page.send(CommandBody::SetPersonalAgentName {
                name: (!name.is_empty()).then_some(name),
            });
        });
        let page = settings.clone();
        save.connect_clicked(move |_| {
            let buffer = page.prompt.buffer();
            let prompt = buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string();
            page.send(CommandBody::SetPersonalAgentDefaults {
                default_name: page.default_name.text().trim().to_owned(),
                prompt,
            });
        });
        settings
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Asks the hub for the agent, and shows the hub's defaults to owners only.
    pub fn load(&self, role: Option<Role>) {
        self.defaults.set_visible(role == Some(Role::Owner));
        self.send(CommandBody::GetPersonalAgent);
    }

    /// Shows what the hub said of the agent.
    pub fn show(&self, agent: &PersonalAgent) {
        self.name
            .set_text(if agent.named { &agent.name } else { "" });
        // The hub's default shows as the hint of an empty name, as on the Mac.
        self.name.set_title(&format!(
            "Your agent's name (default: {})",
            agent.default_name
        ));
        self.default_name.set_text(&agent.default_name);
        self.prompt.buffer().set_text(&agent.prompt);
    }

    fn send(&self, command: CommandBody) {
        let (sender, hub) = {
            let state = self.state.borrow();
            (state.sender.clone(), state.hub.clone())
        };
        let Some(sender) = sender else {
            return;
        };
        let page = self.clone();
        glib::spawn_future_local(async move {
            match sender(hub, command).await {
                Ok(CommandResult::PersonalAgent { agent }) => {
                    page.error.set_visible(false);
                    page.show(&agent);
                    let on_agent = page.state.borrow().on_agent.clone();
                    if let Some(on_agent) = on_agent {
                        on_agent(agent);
                    }
                }
                Ok(_) => page.fail("The hub did not answer with the agent."),
                Err(error) => page.fail(&error),
            }
        });
    }

    fn fail(&self, error: &str) {
        self.error.set_label(error);
        self.error.set_visible(true);
    }
}
