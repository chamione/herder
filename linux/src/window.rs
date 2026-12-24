//! The main window, laid out as the Mac app's `DesktopShell`: a sidebar with the Board, the
//! chats, Hub and the projects, each with its live counts, and the machines' dots at
//! its foot; a list pane with the section's requests and its tasks by day ([`crate::lists`]);
//! and the open session ([`crate::session_view`]) beside it. Narrower, the sidebar slides over
//! and then the list and the session take turns.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use herder_client_core::{ConnectionState, Machine, SessionUpdate};
use herder_protocol::{
    Answer, ApprovalDecision, BotId, BotKind, CommandBody, CommandResult, Event, HostId, ProjectId,
    SessionId, SessionStatus, Timestamp,
};

use crate::draft::{Draft, DraftPage};
use crate::hub::HubPage;
use crate::integrations::{self, IntegrationsPage};
use crate::lists::{self, Lists, Request, RequestKind, Section, SessionKey, Sort, Task};
use crate::machines::MachineOps;
use crate::project_settings::{self, ProjectSettings};
use crate::session::Session;
use crate::session_view::{Sender, SessionView};
use crate::shortcuts::{self, Keymap};
use crate::skills::SkillsPage;
use crate::splash::Splash;
use crate::tasks::TasksPage;

/// How long the lists wait to redraw after a change, so a burst redraws once.
const REDRAW: Duration = Duration::from_millis(120);

/// The main window and the widgets it redraws. Cheap to clone: every field is shared.
// screen: shell
#[derive(Clone)]
pub struct MainWindow {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    /// `shell`, or `welcome` on a device with no machines.
    outer: gtk::Stack,
    splash: Splash,
    demo_banner: adw::Banner,
    shell: adw::OverlaySplitView,
    /// `tasks`, the list and the session; or `hub`.
    main: gtk::Stack,
    split: adw::NavigationSplitView,
    /// Sessions, Tasks, Hub, Skills, Integrations and Bots.
    sections: gtk::ListBox,
    /// Each bot with conversations, under Bots.
    bots: gtk::ListBox,
    /// Chats, first among the places sessions live, over the projects.
    chats: gtk::ListBox,
    projects: gtk::ListBox,
    footer: gtk::Button,
    footer_dots: gtk::Box,
    footer_label: gtk::Label,
    list_page: adw::NavigationPage,
    list_title: gtk::Label,
    list_status: gtk::Label,
    add_session: gtk::Button,
    /// Bots' header buttons: the bots' settings, and adding one.
    bot_settings: gtk::Button,
    add_bot: gtk::Button,
    /// The list's sort menu; none on Hub and Integrations.
    sort_button: gtk::MenuButton,
    search: gtk::SearchEntry,
    list: gtk::Box,
    /// `list`, `empty` or `error`.
    list_stack: gtk::Stack,
    empty: adw::StatusPage,
    error: adw::StatusPage,
    empty_page: adw::NavigationPage,
    session_view: SessionView,
    draft: DraftPage,
    hub: HubPage,
    integrations: IntegrationsPage,
    integrations_row: gtk::ListBoxRow,
    /// The keys the shortcuts have, which Settings rebinds.
    keymap: Rc<RefCell<Keymap>>,
    skills: SkillsPage,
    tasks: TasksPage,
    /// Opens the shown project's settings; only a project's list has it.
    project_settings: gtk::Button,
    /// The shown project's count of open agent tasks, opening Tasks filtered to it.
    project_tasks: gtk::Button,
    state: Rc<RefCell<State>>,
}

/// What the window shows, as of the last change.
#[derive(Default)]
struct State {
    machines: Vec<Machine>,
    /// Every listed session as its events built it.
    sessions: HashMap<SessionKey, Session>,
    section: Section,
    /// The projects the sidebar lists, in row order.
    projects: Vec<ProjectId>,
    /// The bots the sidebar lists under Bots, in row order, with their names.
    bots: Vec<(HostId, BotId, String)>,
    /// How the Board, and a project's list and Chats, are sorted.
    board_sort: Sort,
    sessions_sort: Sort,
    /// Where the sorts are kept across launches; none in the tests.
    sorts_file: Option<std::path::PathBuf>,
    /// The task trees whose agents show.
    unfolded: HashSet<SessionKey>,
    archived_open: bool,
    /// A session created here, to open once its machine lists it.
    opening: Option<SessionKey>,
    /// Whether a redraw of the lists is queued.
    queued: bool,
    sender: Option<Sender>,
    ops: Option<Rc<dyn MachineOps>>,
    /// The latest events asked for of sessions opened before their journal had replayed that
    /// far; see [`MainWindow::ask_latest`].
    latest: HashMap<SessionKey, Latest>,
    /// The session open, which the client was told the window shows.
    shown: Option<SessionKey>,
    /// Tells the client which sessions of a machine the window shows.
    show: Option<Show>,
    /// The project settings open over the window.
    project_settings: Option<ProjectSettings>,
    /// What the hub last said of the person's agent.
    agent: Option<herder_protocol::PersonalAgent>,
    /// The hub asked for the agent, and the agent session listed then: a change asks again.
    agent_asked: Option<(HostId, Option<SessionKey>)>,
}

/// Tells the client which sessions of a machine the window shows: after a reconnect they
/// catch up first.
pub type Show = Rc<dyn Fn(HostId, Vec<SessionId>)>;

/// Where the latest events asked for of a session stand.
enum Latest {
    /// Asked for, or shown until the replay reached them: they are not asked for again.
    Asked,
    /// Folded on their own, the session view shows them until the replay reaches them.
    Shown(Box<Session>),
}

impl MainWindow {
    /// The window, in `app` unless it is a test's.
    pub fn new(app: Option<&adw::Application>) -> Self {
        // Tests share a process under `cargo test`: a test's window starts with no machine
        // an earlier test's sign-in left.
        #[cfg(test)]
        crate::machines::Left::here().forget();
        // The sidebar: the search, the sections, then Chats and the projects; no counts.
        let sections = nav_list();
        sections.append(&nav_row("view-list-bullet-symbolic", "Sessions"));
        sections.append(&nav_row("checkbox-checked-symbolic", "Tasks"));
        sections.append(&nav_row("network-workgroup-symbolic", "Hub"));
        sections.append(&nav_row("accessories-text-editor-symbolic", "Skills"));
        let integrations_row = nav_row("application-x-addon-symbolic", "Integrations");
        // Only owners see it, once a machine says so.
        integrations_row.set_visible(false);
        sections.append(&integrations_row);
        sections.append(&nav_row("herder-bots-symbolic", "Bots"));
        let bots = nav_list();
        let chats = nav_list();
        chats.append(&nav_row("chat-message-new-symbolic", "Chats"));
        let projects = nav_list();
        let footer_dots = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let footer_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .build();
        footer_label.add_css_class("meta");
        let footer_content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer_content.append(&footer_dots);
        footer_content.append(&footer_label);
        // The stalled-work line: shown only while open work waits on an offline machine.
        let footer = gtk::Button::builder()
            .child(&footer_content)
            .visible(false)
            .build();
        footer.add_css_class("flat");
        footer.add_css_class("machines-footer");
        // The sidebar's header holds the main menu alone: New Session is the list's own button
        // and Ctrl+N, Reconnect this menu's item and Ctrl+R.
        let menu = gtk::gio::Menu::new();
        menu.append(Some("Reconnect"), Some("app.reconnect"));
        menu.append(Some("Settings"), Some("win.settings"));
        menu.append(Some("Keyboard shortcuts"), Some("win.cheat-sheet"));
        let main_menu = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main menu")
            .menu_model(&menu)
            .build();
        main_menu.add_css_class("flat");
        let sidebar_header = adw::HeaderBar::builder()
            .show_title(false)
            .show_end_title_buttons(false)
            .build();
        let brand = gtk::Label::new(Some("herder"));
        brand.add_css_class("brand");
        sidebar_header.pack_start(&brand);
        sidebar_header.pack_end(&main_menu);
        let sidebar_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar_content.append(&sections);
        sidebar_content.append(&bots);
        sidebar_content.append(&heading("Projects"));
        sidebar_content.append(&chats);
        sidebar_content.append(&projects);
        // The search, as GNOME's own sidebars have it: what it finds shows in Sessions unless a
        // list of sessions is open.
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search")
            .build();
        search.add_css_class("sidebar-search");
        let sidebar_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&sidebar_content)
            .build();
        let sidebar_view = adw::ToolbarView::new();
        sidebar_view.add_css_class("sidebar-pane");
        sidebar_view.add_top_bar(&sidebar_header);
        sidebar_view.add_top_bar(&search);
        sidebar_view.set_content(Some(&sidebar_scroll));
        sidebar_view.add_bottom_bar(&footer);

        // The list pane.
        let list_title = gtk::Label::builder().xalign(0.0).build();
        list_title.add_css_class("page-title");
        let list_status = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        list_status.add_css_class("meta");
        let titles = gtk::Box::new(gtk::Orientation::Vertical, 0);
        titles.set_valign(gtk::Align::Center);
        titles.append(&list_title);
        titles.append(&list_status);
        let show_sidebar = gtk::Button::builder()
            .icon_name("sidebar-show-symbolic")
            .tooltip_text("Show the sidebar")
            .visible(false)
            .build();
        show_sidebar.add_css_class("flat");
        let add_label = gtk::Label::new(Some("New session"));
        let add_content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_content.append(&gtk::Image::from_icon_name("list-add-symbolic"));
        add_content.append(&add_label);
        let add_session = gtk::Button::builder()
            .child(&add_content)
            .tooltip_text("New session")
            .action_name("win.new-session")
            .build();
        add_session.add_css_class("header-action");
        let list_header = adw::HeaderBar::builder()
            .show_title(false)
            .show_end_title_buttons(false)
            .show_start_title_buttons(false)
            .build();
        list_header.pack_start(&show_sidebar);
        list_header.pack_start(&titles);
        let project_settings = gtk::Button::builder()
            .icon_name("emblem-system-symbolic")
            .tooltip_text("Project settings")
            .visible(false)
            .build();
        project_settings.add_css_class("flat");
        let project_tasks = crate::tasks::count_button();
        list_header.pack_end(&add_session);
        list_header.pack_end(&project_settings);
        list_header.pack_end(&project_tasks);
        let add_bot = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label("Add bot")
                    .build(),
            )
            .tooltip_text("Add bot")
            .visible(false)
            .build();
        add_bot.add_css_class("header-action");
        list_header.pack_end(&add_bot);
        let bot_settings = gtk::Button::builder()
            .icon_name("emblem-system-symbolic")
            .tooltip_text("Bot settings")
            .visible(false)
            .build();
        bot_settings.add_css_class("flat");
        list_header.pack_end(&bot_settings);
        let sort_button = gtk::MenuButton::builder()
            .icon_name("view-sort-descending-symbolic")
            .build();
        sort_button.add_css_class("flat");
        list_header.pack_end(&sort_button);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list.add_css_class("task-list");
        let empty = adw::StatusPage::builder()
            .icon_name("view-list-bullet-symbolic")
            .title("Nothing here yet")
            .build();
        empty.add_css_class("compact");
        let error = adw::StatusPage::builder()
            .icon_name("dialog-error-symbolic")
            .title("Cannot open the profile")
            .build();
        let list_stack = gtk::Stack::new();
        list_stack.add_named(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&list)
                .build(),
            Some("list"),
        );
        list_stack.add_named(&empty, Some("empty"));
        list_stack.add_named(&error, Some("error"));
        let list_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        list_content.append(&list_stack);
        let list_view = adw::ToolbarView::new();
        list_view.add_css_class("list-pane");
        list_view.add_top_bar(&list_header);
        list_view.set_content(Some(&list_content));
        let list_page = adw::NavigationPage::builder()
            .title("Sessions")
            .tag("list")
            .child(&list_view)
            .build();

        // The session, or what shows without one.
        let session_view = SessionView::new();
        let draft = DraftPage::new();
        let empty_header = adw::HeaderBar::builder().show_title(false).build();
        let start = gtk::Button::builder()
            .label("New session")
            .action_name("win.new-session")
            .halign(gtk::Align::Center)
            .build();
        start.add_css_class("pill");
        let empty_status = adw::StatusPage::builder()
            .icon_name("chat-message-new-symbolic")
            .title("No session open")
            .description("Pick one from the list.")
            .child(&start)
            .build();
        empty_status.add_css_class("compact");
        let empty_view = adw::ToolbarView::new();
        empty_view.add_top_bar(&empty_header);
        empty_view.set_content(Some(&empty_status));
        let empty_page = adw::NavigationPage::builder()
            .title("herder")
            .tag("empty")
            .child(&empty_view)
            .build();
        let split = adw::NavigationSplitView::builder()
            .sidebar(&list_page)
            .content(&empty_page)
            .min_sidebar_width(300.0)
            .max_sidebar_width(380.0)
            .sidebar_width_fraction(0.34)
            .build();

        let hub = HubPage::new();
        let main = gtk::Stack::new();
        main.add_named(&split, Some("tasks"));
        main.add_named(hub.widget(), Some("hub"));
        let integrations = IntegrationsPage::new();
        main.add_named(integrations.widget(), Some("integrations"));
        let skills = SkillsPage::new();
        main.add_named(skills.widget(), Some("skills"));
        let tasks = TasksPage::new();
        main.add_named(tasks.widget(), Some("tracker-tasks"));
        main.add_css_class("canvas");

        let shell = adw::OverlaySplitView::builder()
            .sidebar(&sidebar_view)
            .content(&main)
            .min_sidebar_width(220.0)
            .max_sidebar_width(228.0)
            .sidebar_width_fraction(0.2)
            .build();
        shell
            .bind_property("collapsed", &show_sidebar, "visible")
            .sync_create()
            .build();
        let toasts = adw::ToastOverlay::new();
        let (welcome, welcome_new, welcome_existing) = welcome_page();
        let outer = gtk::Stack::new();
        outer.add_named(&shell, Some("shell"));
        outer.add_named(&welcome, Some("welcome"));
        outer.set_visible_child_name("shell");
        let splash = Splash::new();
        let splashed = gtk::Overlay::builder().child(&outer).vexpand(true).build();
        splashed.add_overlay(splash.widget());
        let demo_banner = adw::Banner::builder()
            .title("Demo · sample machines and sessions, to look around")
            .button_label("Leave demo")
            .revealed(false)
            .build();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&demo_banner);
        content.append(&splashed);
        toasts.set_child(Some(&content));

        let window = adw::ApplicationWindow::builder()
            .title("herder")
            .default_width(1280)
            .default_height(820)
            .width_request(360)
            .height_request(294)
            .content(&toasts)
            .build();
        let medium = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            1000.0,
            adw::LengthUnit::Sp,
        ));
        medium.add_setter(&shell, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(medium);
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            680.0,
            adw::LengthUnit::Sp,
        ));
        narrow.add_setter(&shell, "collapsed", Some(&true.to_value()));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        narrow.add_setter(&add_label, "visible", Some(&false.to_value()));
        window.add_breakpoint(narrow.clone());
        window.set_application(app);

        let this = Self {
            window,
            toasts,
            outer,
            splash,
            demo_banner,
            shell,
            main,
            split,
            sections,
            bots,
            chats,
            projects,
            footer: footer.clone(),
            footer_dots,
            footer_label,
            list_page,
            list_title,
            list_status,
            add_session,
            bot_settings,
            add_bot,
            sort_button,
            search,
            list,
            list_stack,
            empty,
            error,
            empty_page,
            session_view,
            draft,
            hub,
            integrations,
            integrations_row,
            // The app's own keys are kept; a test's window keeps the defaults.
            keymap: Rc::new(RefCell::new(Keymap::load(app.map(|_| Keymap::path())))),
            skills,
            tasks,
            project_settings,
            project_tasks,
            state: Rc::default(),
        };
        if let Some(app) = app {
            this.keymap.borrow().apply(app.upcast_ref(), false);
        }

        let shell = this.shell.clone();
        show_sidebar.connect_clicked(move |_| shell.set_show_sidebar(true));
        let picked = this.clone();
        this.sections.connect_row_activated(move |_, row| {
            picked.pick(match row.index() {
                0 => Section::Board,
                1 => Section::Tasks,
                2 => Section::Hub,
                3 => Section::Skills,
                4 => Section::Integrations,
                _ => Section::Bots(None),
            });
        });
        let picked = this.clone();
        this.bots.connect_row_activated(move |_, row| {
            let bot = usize::try_from(row.index())
                .ok()
                .and_then(|at| picked.state.borrow().bots.get(at).cloned());
            if let Some((host_id, bot_id, _)) = bot {
                picked.pick(Section::Bots(Some((host_id, bot_id))));
            }
        });
        let opened = this.clone();
        this.bot_settings.connect_clicked(move |_| {
            // One bot's opens its own page, in Integrations.
            let section = opened.state.borrow().section.clone();
            if let Section::Bots(Some((host_id, bot_id))) = section {
                opened.pick(Section::Integrations);
                opened.integrations.open(&host_id, &bot_id);
            }
        });
        let adder = this.clone();
        this.add_bot
            .connect_clicked(move |button| adder.integrations.add_bot(button, BotKind::Slack));
        let picked = this.clone();
        this.chats
            .connect_row_activated(move |_, _| picked.pick(Section::Chats));
        let picked = this.clone();
        this.projects.connect_row_activated(move |_, row| {
            let project = usize::try_from(row.index())
                .ok()
                .and_then(|at| picked.state.borrow().projects.get(at).cloned());
            if let Some(project) = project {
                picked.pick(Section::Project(project));
            }
        });
        let picked = this.clone();
        footer.connect_clicked(move |_| picked.open_stalled());
        let searched = this.clone();
        this.search.connect_search_changed(move |search| {
            let elsewhere = matches!(
                searched.state.borrow().section,
                Section::Hub | Section::Integrations | Section::Skills | Section::Tasks
            );
            if elsewhere && !search.text().is_empty() {
                searched.pick(Section::Board);
            } else {
                searched.show_lists();
            }
        });
        let opener = this.clone();
        this.session_view
            .set_opener(Rc::new(move |key| opener.open(&key)));
        let opener = this.clone();
        this.integrations
            .set_open_session(Rc::new(move |host_id, session_id| {
                opener.open_run(host_id, session_id);
            }));
        let opener = this.clone();
        this.integrations
            .set_open_machine(Rc::new(move |host_id: &HostId| {
                opener.open_hub_machine(host_id);
            }));
        let compact = this.clone();
        narrow.connect_apply(move |_| compact.session_view.set_compact(true));
        let wide = this.clone();
        narrow.connect_unapply(move |_| wide.session_view.set_compact(false));
        if app.is_some() {
            let file = glib::user_config_dir().join("herder-gtk").join("lists.ini");
            let (board, sessions) = load_sorts(&file);
            let mut state = this.state.borrow_mut();
            state.board_sort = board;
            state.sessions_sort = sessions;
            state.sorts_file = Some(file);
        }
        let sorter = this.clone();
        let sort = gtk::gio::SimpleAction::new_stateful(
            "sort",
            Some(glib::VariantTy::STRING),
            &Sort::default().title().to_variant(),
        );
        sort.connect_activate(move |action, value| {
            let Some(sort) = value
                .and_then(|value| value.get::<String>())
                .and_then(|title| Sort::named(&title))
            else {
                return;
            };
            action.set_state(&sort.title().to_variant());
            sorter.set_sort(sort);
        });
        this.window.add_action(&sort);
        let opener = this.clone();
        this.draft.set_opened(Rc::new(move |key| {
            opener.state.borrow_mut().opening = Some(key.clone());
            opener.open(&key);
        }));
        let repicker = this.clone();
        this.draft
            .set_repick(Rc::new(move || repicker.new_session()));
        let creator = this.clone();
        let action = gtk::gio::SimpleAction::new("new-session", None);
        action.connect_activate(move |_, _| creator.new_session());
        this.window.add_action(&action);
        this.add_shortcut_actions();
        let remover = this.clone();
        this.hub
            .set_remove_account(Rc::new(move |host_id, account_id| {
                remover.send(host_id, CommandBody::RemoveAccount { account_id });
            }));
        let adder = this.clone();
        this.hub
            .set_add(Rc::new(move || adder.hub.add_machine(&adder.window, "")));
        let adder = this.clone();
        let add_first = gtk::Button::builder().label("Add machine").build();
        add_first.add_css_class("pill");
        add_first.add_css_class("suggested-action");
        add_first.set_halign(gtk::Align::Center);
        add_first.connect_clicked(move |_| adder.hub.add_machine(&adder.window, ""));
        this.empty.set_child(Some(&add_first));
        let adder = this.clone();
        welcome_existing.connect_clicked(move |_| adder.hub.add_machine(&adder.window, ""));
        let window = this.window.clone();
        welcome_new.connect_clicked(move |_| new_to_herder(&window));
        let toaster = this.clone();
        this.integrations
            .set_toast(Rc::new(move |message| toaster.toast(message)));
        let toaster = this.clone();
        this.skills
            .set_toast(Rc::new(move |message| toaster.toast(message)));
        let opener = this.clone();
        this.project_settings
            .connect_clicked(move |_| opener.open_project_settings());
        let opener = this.clone();
        this.project_tasks.connect_clicked(move |_| {
            let section = opener.state.borrow().section.clone();
            if let Section::Project(project) = section {
                opener.pick(Section::Tasks);
                opener.tasks.filter(Some(project));
            }
        });
        let opener = this.clone();
        this.tasks
            .set_open_session(Rc::new(move |host_id, session_id| {
                opener.open_run(host_id, session_id);
            }));
        let counted = this.clone();
        this.tasks
            .set_changed(Rc::new(move || counted.show_project_tasks()));
        // The hubs are asked again while Tasks or a project's list shows; nothing pushes tasks.
        let weak = Rc::downgrade(&this.state);
        let polled = this.tasks.clone();
        glib::timeout_add_local(crate::tasks::POLL, move || {
            let Some(state) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let wanted = matches!(state.borrow().section, Section::Tasks | Section::Project(_));
            if wanted {
                polled.refresh();
            }
            glib::ControlFlow::Continue
        });
        this.pick(Section::Board);
        this
    }

    /// The actions the shortcuts and the main menu activate, beyond New Session.
    fn add_shortcut_actions(&self) {
        let add = |name: &str, activate: Box<dyn Fn(&Self)>| {
            let action = gtk::gio::SimpleAction::new(name, None);
            let this = self.clone();
            action.connect_activate(move |_, _| activate(&this));
            self.window.add_action(&action);
        };
        add(
            "cheat-sheet",
            Box::new(|this| {
                shortcuts::cheat_sheet(&this.keymap.borrow()).present(Some(&this.window));
            }),
        );
        add(
            "settings",
            Box::new(|this| {
                shortcuts::settings(Rc::clone(&this.keymap), this.window.application())
                    .present(Some(&this.window));
            }),
        );
        add(
            "toggle-sidebar",
            Box::new(|this| this.shell.set_show_sidebar(!this.shell.shows_sidebar())),
        );
        add("go-board", Box::new(|this| this.pick(Section::Board)));
        add("go-chats", Box::new(|this| this.pick(Section::Chats)));
        add("go-hub", Box::new(|this| this.pick(Section::Hub)));
        add(
            "go-integrations",
            Box::new(|this| {
                // Only owners have it.
                if this.integrations_row.is_visible() {
                    this.pick(Section::Integrations);
                }
            }),
        );
    }

    /// Shows the shown project's count of open agent tasks, only while it has some.
    fn show_project_tasks(&self) {
        let section = self.state.borrow().section.clone();
        let count = match section {
            Section::Project(project) => {
                crate::tasks::open_agent_tasks(&self.tasks.tasks(), &project)
            }
            _ => 0,
        };
        self.project_tasks.set_visible(count > 0);
        self.project_tasks
            .set_label(&crate::tasks::count_words(count));
    }

    /// Opens the shown project's settings over the window.
    fn open_project_settings(&self) {
        let (section, sender, machines) = {
            let state = self.state.borrow();
            (
                state.section.clone(),
                state.sender.clone(),
                state.machines.clone(),
            )
        };
        let (Section::Project(project_id), Some(sender)) = (section, sender) else {
            return;
        };
        let skills = self.clone();
        let settings = ProjectSettings::new(
            project_id,
            project_settings::Context {
                sender,
                open_skills: Rc::new(move || skills.pick(Section::Skills)),
            },
        );
        settings.show(&machines);
        let closed = self.clone();
        settings.dialog().connect_closed(move |_| {
            closed.state.borrow_mut().project_settings = None;
        });
        settings.dialog().present(Some(&self.window));
        self.state.borrow_mut().project_settings = Some(settings);
    }

    /// Marks the window as the demo's, with the band that says so and closes it.
    // screen: demo-banner
    pub fn set_demo(&self) {
        self.demo_banner.set_revealed(true);
        let window = self.window.clone();
        self.demo_banner
            .connect_button_clicked(move |_| window.close());
    }

    /// Shows the launch splash, before the client lists the machines, until they have
    /// answered or the Board has sessions.
    pub fn show_splash(&self) {
        self.splash.show();
    }

    /// Hides the splash: the profile could not be opened, which says why.
    pub fn hide_splash(&self) {
        self.splash.hide();
    }

    /// Hides the splash once there is something to show: a machine connected, none still
    /// connecting, or the Board lists a task.
    fn hide_splash_when_ready(&self) {
        if !self.splash.shown() {
            return;
        }
        let ready = {
            let state = self.state.borrow();
            let machines = &state.machines;
            let opened = machines
                .iter()
                .any(|m| m.connection == ConnectionState::Connected)
                || !machines
                    .iter()
                    .any(|m| m.connection == ConnectionState::Connecting);
            opened || {
                let lists = Lists {
                    machines,
                    sessions: &state.sessions,
                };
                let board = lists.view(&Section::Board, "", Sort::default(), |_| String::new());
                !board.days.is_empty() || !board.requests.is_empty()
            }
        };
        if ready {
            self.splash.hide();
        }
    }

    /// Signs this device in from a herder:// link opened with the app.
    pub fn open_link(&self, link: &str) {
        self.hub.add_machine(&self.window, link);
    }

    pub fn present(&self) {
        self.window.present();
    }

    /// Where the session view's and the lists' commands go.
    pub fn set_sender(&self, sender: Sender) {
        self.state.borrow_mut().sender = Some(Rc::clone(&sender));
        let window = self.clone();
        self.hub
            .set_on_agent(Rc::new(move |agent| window.took_agent(Some(agent))));
        let window = self.clone();
        self.integrations
            .set_on_agent(Rc::new(move |agent| window.took_agent(Some(agent))));
        self.hub.set_sender(Rc::clone(&sender));
        self.integrations.set_sender(Rc::clone(&sender));
        self.skills.set_sender(Rc::clone(&sender));
        self.tasks.set_sender(Rc::clone(&sender));
        self.draft.set_sender(Rc::clone(&sender));
        self.session_view.set_sender(sender);
    }

    /// What the window tells which session it shows.
    pub fn set_show(&self, show: Show) {
        self.state.borrow_mut().show = Some(show);
    }

    /// What adds, renames, reconnects and forgets machines.
    pub fn set_ops(&self, ops: Rc<dyn MachineOps>) {
        self.state.borrow_mut().ops = Some(Rc::clone(&ops));
        self.hub.set_ops(ops);
    }

    /// Has Hub name the newest herder release, asked once a day.
    pub fn watch_releases(&self) {
        self.hub.watch_releases();
    }

    /// Keeps what Remote access saw working from outside in `sightings`.
    pub fn set_sightings(&self, sightings: crate::remote::Sightings) {
        self.hub.set_sightings(sightings);
    }

    /// Sends `command` to `host_id`; a refusal shows as a toast.
    fn send(&self, host_id: HostId, command: CommandBody) {
        let Some(sender) = self.state.borrow().sender.clone() else {
            return;
        };
        let reply = sender(host_id, command);
        let window = self.clone();
        glib::spawn_future_local(async move {
            if let Err(message) = reply.await {
                window.toast(&message);
            }
        });
    }

    /// Shows `message` briefly over the window.
    pub fn toast(&self, message: &str) {
        self.toasts.add_toast(
            adw::Toast::builder()
                .title(glib::markup_escape_text(message))
                .timeout(6)
                .build(),
        );
    }

    /// Shows `section` in the list pane, or Hub.
    fn pick(&self, section: Section) {
        self.state.borrow_mut().section = section.clone();
        // Hub opens on its Overview each time, as on the web, not on the section last left.
        if matches!(section, Section::Hub) {
            self.hub.pop_to_root();
            self.hub.show_section(crate::hub::Section::Overview);
        }
        self.main.set_visible_child_name(match section {
            Section::Hub => "hub",
            Section::Integrations => "integrations",
            Section::Skills => "skills",
            Section::Tasks => "tracker-tasks",
            _ => "tasks",
        });
        self.project_settings
            .set_visible(matches!(section, Section::Project(_)));
        match section {
            // Tasks from the sidebar shows every task.
            Section::Tasks => {
                self.tasks.filter(None);
                self.tasks.refresh();
            }
            Section::Project(_) => self.tasks.refresh(),
            _ => {}
        }
        self.show_project_tasks();
        if self.shell.is_collapsed() {
            self.shell.set_show_sidebar(false);
        }
        self.mark_sidebar();
        self.show_lists();
    }

    /// Selects the sidebar row of the section shown, and only it.
    fn mark_sidebar(&self) {
        let state = self.state.borrow();
        let select = |list: &gtk::ListBox, at: Option<usize>| match at
            .and_then(|at| list.row_at_index(i32::try_from(at).ok()?))
        {
            Some(row) => list.select_row(Some(&row)),
            None => list.unselect_all(),
        };
        let (section, chats, project) = match &state.section {
            Section::Board => (Some(0), None, None),
            Section::Tasks => (Some(1), None, None),
            Section::Hub => (Some(2), None, None),
            Section::Skills => (Some(3), None, None),
            Section::Integrations => (Some(4), None, None),
            Section::Bots(None) => (Some(5), None, None),
            Section::Bots(Some(_)) => (None, None, None),
            Section::Chats => (None, Some(0), None),
            Section::Project(id) => (
                None,
                None,
                state.projects.iter().position(|known| known == id),
            ),
        };
        let bot = match &state.section {
            Section::Bots(Some((host_id, bot_id))) => state
                .bots
                .iter()
                .position(|(host, id, _)| host == host_id && id == bot_id),
            _ => None,
        };
        select(&self.sections, section);
        select(&self.bots, bot);
        select(&self.chats, chats);
        select(&self.projects, project);
    }

    /// Opens `key`'s session beside the list.
    pub fn open(&self, key: &SessionKey) {
        if !self.show_session(key) {
            return;
        }
        self.shown(key);
        self.ask_latest(key);
        if self.main.visible_child_name().as_deref() != Some("tasks") {
            let section = self.state.borrow().section.clone();
            if matches!(
                section,
                Section::Hub | Section::Integrations | Section::Skills | Section::Tasks
            ) {
                self.state.borrow_mut().section = Section::Board;
                self.main.set_visible_child_name("tasks");
                self.mark_sidebar();
            }
        }
        if self.split.content().as_ref() != Some(self.session_view.page()) {
            self.split.set_content(Some(self.session_view.page()));
        }
        self.split.set_show_content(true);
        self.show_lists();
    }

    /// Opens a job's run: its session on its machine, or the hub's copy of it when this
    /// device does not reach that machine.
    pub(crate) fn open_run(&self, host_id: &HostId, session_id: &SessionId) {
        let key = {
            let state = self.state.borrow();
            let lists = |m: &Machine| m.sessions.iter().any(|h| &h.session_id == session_id);
            state
                .machines
                .iter()
                .filter(|m| lists(m))
                .min_by_key(|m| &m.host_id != host_id)
                .map(|m| SessionKey {
                    host_id: m.host_id.clone(),
                    session_id: session_id.clone(),
                })
        };
        if let Some(key) = key {
            self.open(&key);
        }
    }

    /// Shows `key`'s session in the session view as it stands; whether it is listed.
    fn show_session(&self, key: &SessionKey) -> bool {
        let state = self.state.borrow();
        let Some(machine) = state.machines.iter().find(|m| m.host_id == key.host_id) else {
            return false;
        };
        if !machine
            .sessions
            .iter()
            .any(|head| head.session_id == key.session_id)
        {
            return false;
        }
        let empty = Session::default();
        let (session, latest) = match state.latest.get(key) {
            Some(Latest::Shown(latest)) => (&**latest, true),
            _ => (state.sessions.get(key).unwrap_or(&empty), false),
        };
        // The models this app's sessions of the same provider use.
        let mut recent: Vec<String> = state
            .sessions
            .values()
            .filter(|other| other.provider.is_some() && other.provider == session.provider)
            .map(|other| other.model.clone())
            .filter(|model| !model.is_empty())
            .collect();
        recent.sort();
        recent.dedup();
        // A child's agents act for its primary's user, whichever machine the primary runs on.
        let is_child = machine
            .sessions
            .iter()
            .any(|head| head.session_id == key.session_id && head.parent.is_some());
        let acts_for = if is_child {
            Lists {
                machines: &state.machines,
                sessions: &state.sessions,
            }
            .parent_of(key)
            .and_then(|parent| state.sessions.get(&parent))
            .and_then(|parent| parent.acts_for.clone())
        } else {
            session.acts_for.clone()
        };
        self.session_view.set_acts_for(acts_for);
        self.session_view
            .show(key, session, machine, &state.machines, recent, latest);
        true
    }

    /// Tells the client that `key` is the session open, and that the machine of the one open
    /// before, if another, shows none now.
    fn shown(&self, key: &SessionKey) {
        let (before, show) = {
            let mut state = self.state.borrow_mut();
            if state.shown.as_ref() == Some(key) {
                return;
            }
            (state.shown.replace(key.clone()), state.show.clone())
        };
        let Some(show) = show else {
            return;
        };
        if let Some(before) = before.filter(|before| before.host_id != key.host_id) {
            show(before.host_id, Vec::new());
        }
        show(key.host_id.clone(), vec![key.session_id.clone()]);
    }

    /// Asks once for the latest events of `key` while its journal is still on its way. A
    /// session this app holds little of replays from its start, which takes minutes for a long
    /// one on a slow link, and its latest messages come last: the view shows them meanwhile.
    fn ask_latest(&self, key: &SessionKey) {
        let sender = {
            let mut state = self.state.borrow_mut();
            if state.latest.contains_key(key) {
                return;
            }
            let held = state.sessions.get(key).map_or(0, |session| session.seq);
            let head = state
                .machines
                .iter()
                .find(|machine| machine.host_id == key.host_id)
                .and_then(|machine| {
                    machine
                        .sessions
                        .iter()
                        .find(|head| head.session_id == key.session_id)
                })
                .map_or(0, |head| head.head_seq);
            let Some(sender) = state.sender.clone().filter(|_| held < head) else {
                return;
            };
            state.latest.insert(key.clone(), Latest::Asked);
            sender
        };
        let command = CommandBody::GetLatestEvents {
            session_id: key.session_id.clone(),
        };
        let reply = sender(key.host_id.clone(), command);
        let (window, key) = (self.clone(), key.clone());
        glib::spawn_future_local(async move {
            // Not shown when it fails: the replay brings them in any case.
            if let Ok(CommandResult::LatestEvents { events }) = reply.await {
                window.show_latest(&key, events);
            }
        });
    }

    /// Shows `events`, the latest of `key`, until the replay reaches them.
    pub fn show_latest(&self, key: &SessionKey, events: Vec<Event>) {
        {
            let mut state = self.state.borrow_mut();
            let held = state.sessions.get(key).map_or(0, |session| session.seq);
            if !events.last().is_some_and(|last| last.seq > held) {
                return;
            }
            let mut latest = Session::default();
            latest.apply(&SessionUpdate {
                events,
                streaming: Vec::new(),
            });
            state
                .latest
                .insert(key.clone(), Latest::Shown(Box::new(latest)));
        }
        if self.session_view.key().as_ref() == Some(key) {
            self.show_session(key);
        }
    }

    /// Asks the person's hub for their agent when the hub connects and whenever the listed
    /// agent session changes; forgets it while no hub is connected.
    fn ask_agent(&self) {
        let (hub, listed, sender) = {
            let state = self.state.borrow();
            let lists = Lists {
                machines: &state.machines,
                sessions: &state.sessions,
            };
            (
                crate::personal_agent::hub(&state.machines).map(|hub| hub.host_id.clone()),
                lists.agent().map(|task| task.key),
                state.sender.clone(),
            )
        };
        let Some(hub) = hub else {
            let mut state = self.state.borrow_mut();
            state.agent = None;
            state.agent_asked = None;
            return;
        };
        let asked = Some((hub.clone(), listed));
        if self.state.borrow().agent_asked == asked {
            return;
        }
        self.state.borrow_mut().agent_asked = asked;
        let Some(sender) = sender else {
            return;
        };
        let reply = sender(hub, CommandBody::GetPersonalAgent);
        let window = self.clone();
        glib::spawn_future_local(async move {
            // Not shown when it fails: the row then goes by "Agent".
            if let Ok(CommandResult::PersonalAgent { agent }) = reply.await {
                window.took_agent(Some(agent));
            }
        });
    }

    /// Takes what the hub said of the person's agent.
    pub fn took_agent(&self, agent: Option<herder_protocol::PersonalAgent>) {
        self.state.borrow_mut().agent = agent;
        self.queue_lists();
    }

    /// Takes the client's machines, keeping what is open, and drops what the subscriptions
    /// said of sessions no longer listed.
    pub fn show_machines(&self, machines: &[Machine]) {
        let listed = lists::keys(machines);
        {
            let mut state = self.state.borrow_mut();
            state.machines = machines.to_vec();
            state.sessions.retain(|key, _| listed.contains(key));
        }
        // The open session follows its machine, or closes when no longer listed.
        if let Some(key) = self.session_view.key()
            && !self.show_session(&key)
        {
            self.session_view.close();
            self.split.set_content(Some(&self.empty_page));
        }
        let opening = self.state.borrow().opening.clone();
        if let Some(key) = opening
            && listed.contains(&key)
        {
            self.state.borrow_mut().opening = None;
            self.open(&key);
        }
        self.ask_agent();
        self.hide_splash_when_ready();
        self.draft.show_machines(machines);
        self.hub.show(machines);
        // Welcome, as on the Mac, on a device with no machines.
        self.outer.set_visible_child_name(if machines.is_empty() {
            "welcome"
        } else {
            "shell"
        });
        self.integrations.show(machines);
        self.skills.show(machines);
        // A hub newly reachable is asked at once while its tasks show.
        let wanted = matches!(
            self.state.borrow().section,
            Section::Tasks | Section::Project(_)
        );
        if self.tasks.show(machines) && wanted {
            self.tasks.refresh();
        }
        let open = self.state.borrow().project_settings.clone();
        if let Some(open) = open {
            open.show(machines);
        }
        let owner = integrations::shows_integrations(machines);
        self.integrations_row.set_visible(owner);
        if !owner && self.state.borrow().section == Section::Integrations {
            self.pick(Section::Hub);
        }
        self.queue_lists();
    }

    /// Folds in an update of `key`'s session.
    pub fn apply(&self, key: &SessionKey, update: &SessionUpdate) {
        {
            let mut state = self.state.borrow_mut();
            // An update can outrun the machine list that drops its session.
            let listed = state.machines.iter().any(|machine| {
                machine.host_id == key.host_id
                    && machine
                        .sessions
                        .iter()
                        .any(|head| head.session_id == key.session_id)
            });
            if !listed {
                return;
            }
            let session = state.sessions.entry(key.clone()).or_default();
            session.apply(update);
            let held = session.seq;
            // The replay reached the latest events shown meanwhile.
            if let Some(Latest::Shown(latest)) = state.latest.get(key)
                && held >= latest.seq
            {
                state.latest.insert(key.clone(), Latest::Asked);
            }
        }
        if self.session_view.key().as_ref() == Some(key) {
            self.show_session(key);
        }
        self.queue_lists();
    }

    /// Shows why the profile could not be opened, in place of the lists.
    pub fn show_error(&self, message: &str) {
        self.error
            .set_description(Some(&glib::markup_escape_text(message)));
        self.list_stack.set_visible_child_name("error");
    }

    /// Redraws the lists soon, once for a burst of changes.
    fn queue_lists(&self) {
        if std::mem::replace(&mut self.state.borrow_mut().queued, true) {
            return;
        }
        let window = self.clone();
        glib::timeout_add_local_once(REDRAW, move || window.show_lists());
    }

    /// Redraws the sidebar and the list pane from the state.
    // screen: board
    // screen: project-sessions
    fn show_lists(&self) {
        self.state.borrow_mut().queued = false;
        self.show_sidebar();
        let state = self.state.borrow();
        let lists = Lists {
            machines: &state.machines,
            sessions: &state.sessions,
        };
        let section = state.section.clone();
        let sort = match section {
            Section::Board => Some((state.board_sort, &Sort::BOARD)),
            Section::Chats | Section::Project(_) => Some((state.sessions_sort, &Sort::SESSIONS)),
            Section::Bots(_)
            | Section::Hub
            | Section::Integrations
            | Section::Skills
            | Section::Tasks => None,
        };
        self.show_sort(sort);
        let sort = sort.map_or_else(Sort::default, |(sort, _)| sort);
        let title = match &section {
            Section::Board => "Sessions".to_owned(),
            Section::Chats => "Chats".to_owned(),
            Section::Bots(None) => "Bots".to_owned(),
            Section::Bots(Some((host_id, bot_id))) => self.bot_name(host_id, bot_id),
            Section::Hub => "Hub".to_owned(),
            Section::Integrations => "Integrations".to_owned(),
            Section::Skills => "Skills".to_owned(),
            Section::Tasks => "Tasks".to_owned(),
            Section::Project(id) => lists
                .projects()
                .into_iter()
                .find(|p| p.project_id == *id)
                .map_or_else(|| id.to_string(), |p| p.name),
        };
        self.list_title.set_label(&title);
        self.list_page.set_title(&title);
        let (waiting, running) = lists.counts(&section);
        let status = match (waiting, running) {
            _ if state.machines.is_empty() => lists::fleet_status(&state.machines),
            (0, 0) if section == Section::Board => lists::fleet_status(&state.machines),
            (0, 0) => "Nothing running".to_owned(),
            (0, running) => format!("{running} working"),
            (waiting, 0) => format!("{waiting} waiting for you"),
            (waiting, running) => format!("{waiting} waiting for you · {running} working"),
        };
        self.list_status.set_label(&status);
        if self.list_stack.visible_child_name().as_deref() == Some("error") {
            return;
        }
        let now = Timestamp::now();
        let bots = matches!(section, Section::Bots(_));
        self.add_session.set_visible(!bots);
        let owner = integrations::shows_integrations(&state.machines);
        self.add_bot
            .set_visible(bots && !integrations::bot_machines(&state.machines).is_empty());
        // One bot's opens its own page; the bots' settings are in Integrations.
        self.bot_settings
            .set_visible(owner && matches!(section, Section::Bots(Some(_))));
        let view = if bots {
            lists.bot_view(&section, &self.search.text(), |host_id, bot_id| {
                self.bot_name(host_id, bot_id)
            })
        } else {
            lists.view(&section, &self.search.text(), sort, day)
        };
        let open = self.session_view.key();
        let unfolded = state.unfolded.clone();
        let archived_open = state.archived_open;
        let no_machines = state.machines.is_empty();
        // The person's agent, pinned on the Board and the chats: running, or why it waits.
        let pinned = matches!(section, Section::Board | Section::Chats)
            && crate::personal_agent::hub(&state.machines).is_some();
        let agent_name = state
            .agent
            .as_ref()
            .map_or_else(|| "Agent".to_owned(), |agent| agent.name.clone());
        let waiting = state.agent.as_ref().and_then(|agent| agent.waiting.clone());
        let agent = view.agent.clone();
        let pinned = pinned && (agent.is_some() || waiting.is_some());
        drop(state);

        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        if view.requests.is_empty() && view.days.is_empty() && view.archived.is_empty() && !pinned {
            if no_machines {
                self.empty.set_title("No machines yet");
                self.empty.set_description(Some(
                    "Add a machine that runs <tt>herder daemon</tt>, from a link a herder app \
                     of yours shares.",
                ));
                if let Some(child) = self.empty.child() {
                    child.set_visible(true);
                }
            } else if bots {
                self.empty.set_title(&if self.search.text().is_empty() {
                    "No bot conversations yet".to_owned()
                } else {
                    format!("No sessions match “{}”", self.search.text())
                });
                self.empty.set_description(None);
                if let Some(child) = self.empty.child() {
                    child.set_visible(false);
                }
            } else if !self.search.text().is_empty() {
                self.empty
                    .set_title(&format!("No tasks match “{}”", self.search.text()));
                self.empty.set_description(None);
                if let Some(child) = self.empty.child() {
                    child.set_visible(false);
                }
            } else {
                self.empty.set_title(if section == Section::Board {
                    "Nothing open"
                } else {
                    "No sessions yet"
                });
                self.empty.set_description(Some(
                    "Sessions you start, and those waiting on you, show here.",
                ));
                if let Some(child) = self.empty.child() {
                    child.set_visible(false);
                }
            }
            self.list_stack.set_visible_child_name("empty");
            return;
        }
        self.list_stack.set_visible_child_name("list");
        if pinned {
            let card = crate::personal_agent::row(
                &agent_name,
                agent.as_ref(),
                waiting.as_deref(),
                agent.as_ref().map(|task| &task.key) == open.as_ref(),
            );
            if let Some(key) = agent.map(|task| task.key) {
                let window = self.clone();
                card.connect_row_activated(move |_, _| window.open(&key));
            }
            self.list.append(&card);
        }
        if !view.requests.is_empty() {
            let heading = heading(&format!("Requests  {}", view.requests.len()));
            heading.add_css_class("attention");
            self.list.append(&heading);
            for request in &view.requests {
                self.list.append(&self.request_card(request, now));
            }
        }
        for (day, tasks) in &view.days {
            if !day.is_empty() {
                self.list.append(&heading(day));
            }
            self.list
                .append(&self.task_card(tasks, now, open.as_ref(), &unfolded, false));
        }
        if !view.archived.is_empty() {
            // "Archived · 3 ›", as every list folds its archived tasks.
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&heading(&format!("Archived · {}", view.archived.len())));
            content.append(&gtk::Image::from_icon_name(if archived_open {
                "pan-down-symbolic"
            } else {
                "pan-end-symbolic"
            }));
            let toggle = gtk::Button::builder().child(&content).build();
            toggle.add_css_class("flat");
            toggle.add_css_class("section-toggle");
            let window = self.clone();
            toggle.connect_clicked(move |_| {
                {
                    let mut state = window.state.borrow_mut();
                    state.archived_open = !state.archived_open;
                }
                window.show_lists();
            });
            self.list.append(&toggle);
            if archived_open {
                self.list.append(&self.task_card(
                    &view.archived,
                    now,
                    open.as_ref(),
                    &unfolded,
                    true,
                ));
            }
        }
    }

    /// The list's sort menu, `sort` and its choices, ticked; hidden for none.
    // screen: board-sort
    fn show_sort(&self, sort: Option<(Sort, &[Sort; 3])>) {
        self.sort_button.set_visible(sort.is_some());
        let Some((sort, choices)) = sort else {
            return;
        };
        let menu = gio::Menu::new();
        let section = gio::Menu::new();
        for choice in choices {
            section.append(
                Some(choice.title()),
                Some(&gio::Action::print_detailed_name(
                    "win.sort",
                    Some(&choice.title().to_variant()),
                )),
            );
        }
        menu.append_section(Some("Sort by"), &section);
        self.sort_button.set_menu_model(Some(&menu));
        self.sort_button
            .set_tooltip_text(Some(&format!("Sort the list: {}", sort.title())));
        if let Some(action) = self.window.lookup_action("sort") {
            action.change_state(&sort.title().to_variant());
        }
    }

    /// Sorts the list shown by `sort`, and keeps it for next time.
    fn set_sort(&self, sort: Sort) {
        {
            let mut state = self.state.borrow_mut();
            match state.section {
                Section::Board => state.board_sort = sort,
                Section::Chats | Section::Project(_) => state.sessions_sort = sort,
                Section::Bots(_)
                | Section::Hub
                | Section::Integrations
                | Section::Skills
                | Section::Tasks => return,
            }
            if let Some(file) = &state.sorts_file {
                save_sorts(file, state.board_sort, state.sessions_sort);
            }
        }
        self.show_lists();
    }

    /// Redraws the sidebar's counts, projects and machines.
    // screen: sidebar
    fn show_sidebar(&self) {
        let state = self.state.borrow();
        let lists = Lists {
            machines: &state.machines,
            sessions: &state.sessions,
        };
        let bots: Vec<(HostId, BotId, String)> = lists
            .bots()
            .into_iter()
            .map(|bot| {
                let name = self.bot_name(&bot.host_id, &bot.bot_id);
                (bot.host_id, bot.bot_id, name)
            })
            .collect();
        let bots_changed = bots != state.bots;
        let projects = lists.projects();
        let ids: Vec<ProjectId> = projects.iter().map(|p| p.project_id.clone()).collect();
        let changed = ids != state.projects;
        drop(state);
        if bots_changed {
            self.bots.remove_all();
            for (_, _, name) in &bots {
                self.bots.append(&bot_row(name));
            }
            self.state.borrow_mut().bots = bots;
            self.mark_sidebar();
        }
        if changed {
            self.projects.remove_all();
            for project in &projects {
                self.projects.append(&project_row(&project.name));
            }
            self.state.borrow_mut().projects = ids;
            self.mark_sidebar();
        }
        self.show_stalled_work();
    }

    /// The one thing the sidebar says about the machines: that open work waits on one that is
    /// offline; nothing while all is well. It opens that machine's page, or Hub for several.
    // screen: stalled-work
    fn show_stalled_work(&self) {
        let line = lists::stalled_line(&self.state.borrow().machines);
        while let Some(child) = self.footer_dots.first_child() {
            self.footer_dots.remove(&child);
        }
        let dot = gtk::Box::builder().valign(gtk::Align::Center).build();
        dot.add_css_class("dot");
        dot.add_css_class("offline");
        self.footer_dots.append(&dot);
        self.footer_label
            .set_label(line.as_deref().unwrap_or_default());
        self.footer.set_tooltip_text(line.as_deref());
        self.footer.set_visible(line.is_some());
    }

    /// Opens the offline machine the stalled-work line names, or Hub's Machines when it names
    /// several.
    fn open_stalled(&self) {
        let host = {
            let state = self.state.borrow();
            match lists::stalled(&state.machines).as_slice() {
                [(machine, _)] => Some(machine.host_id.clone()),
                _ => None,
            }
        };
        match host {
            Some(host) => self.open_hub_machine(&host),
            None => {
                self.pick(Section::Hub);
                self.hub.show_section(crate::hub::Section::Machines);
            }
        }
    }

    /// Opens a machine's page from outside Hub, over Machines, which lists it: Back lands
    /// there.
    fn open_hub_machine(&self, host_id: &HostId) {
        self.pick(Section::Hub);
        self.hub.show_section(crate::hub::Section::Machines);
        self.hub.open(host_id);
    }

    /// A bot's name as its machine has it, once Integrations listed its bots; else its id.
    fn bot_name(&self, host_id: &HostId, bot_id: &BotId) -> String {
        self.integrations
            .bot(host_id, bot_id)
            .map_or_else(|| bot_id.to_string(), |bot| bot.name)
    }

    /// A request's card: what waits, on which session, and its answers.
    // screen: request-card
    fn request_card(&self, request: &Request, now: Timestamp) -> gtk::Box {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        card.add_css_class("card");
        card.add_css_class("request-card");
        let (what, shown) = lists::request_ask(&request.kind);
        let icon = match &request.kind {
            RequestKind::Approval { .. } => "security-high-symbolic",
            RequestKind::Question { .. } => "dialog-question-symbolic",
        };
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let mark = gtk::Image::from_icon_name(icon);
        mark.add_css_class("request-mark");
        top.append(&mark);
        let kind = gtk::Label::builder()
            .label(&what)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        kind.add_css_class("request-kind");
        let age = gtk::Label::new(Some(&lists::age(request.since, now)));
        age.add_css_class("meta");
        top.append(&kind);
        top.append(&age);
        card.append(&top);

        let session = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        session.append(&glyph(SessionStatus::NeedsYou, true));
        let title = gtk::Label::builder()
            .label(&request.title)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("row-title");
        let machine = gtk::Label::builder()
            .label(format!("· {}", request.machine))
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        machine.add_css_class("meta");
        session.append(&title);
        session.append(&machine);
        session.append(&gtk::Image::from_icon_name("go-next-symbolic"));
        let opener = gtk::Button::builder().child(&session).build();
        opener.add_css_class("flat");
        opener.add_css_class("request-session");
        let window = self.clone();
        let key = request.key.clone();
        opener.connect_clicked(move |_| window.open(&key));
        card.append(&opener);

        match &request.kind {
            RequestKind::Approval { id, secret, .. } => {
                // Wrapped only at its spaces; a right click copies it as given, without the
                // word joiners that hold its paths together on screen.
                let command = shown.unwrap_or_default();
                let code = gtk::Label::builder()
                    .label(lists::unbroken(&command))
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .build();
                code.add_css_class("request-code");
                let copy = gtk::GestureClick::builder().button(3).build();
                copy.connect_pressed(move |gesture, _, _, _| {
                    if let Some(widget) = gesture.widget() {
                        widget.clipboard().set_text(&command);
                    }
                });
                code.add_controller(copy);
                card.append(&code);
                let buttons = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(8)
                    .halign(gtk::Align::End)
                    .build();
                // A secret is stored from the session's card, which takes the value.
                let decisions: &[_] = if *secret {
                    &[("Deny", ApprovalDecision::Deny, "deny")]
                } else {
                    &[
                        ("Deny", ApprovalDecision::Deny, "deny"),
                        ("Allow", ApprovalDecision::Allow, "allow"),
                    ]
                };
                for &(label, decision, class) in decisions {
                    let kind = if decision == ApprovalDecision::Allow {
                        crate::design::Kind::Primary
                    } else {
                        crate::design::Kind::Secondary
                    };
                    let button = crate::design::button(label, kind);
                    button.add_css_class(class);
                    let window = self.clone();
                    let key = request.key.clone();
                    let id = id.clone();
                    button.connect_clicked(move |button| {
                        button.set_sensitive(false);
                        window.send(
                            key.host_id.clone(),
                            CommandBody::AnswerApproval {
                                session_id: key.session_id.clone(),
                                approval_id: id.clone(),
                                decision,
                            },
                        );
                    });
                    buttons.append(&button);
                }
                if *secret {
                    let open = crate::design::button("Open", crate::design::Kind::Primary);
                    open.add_css_class("allow");
                    let window = self.clone();
                    let key = request.key.clone();
                    open.connect_clicked(move |_| window.open(&key));
                    buttons.append(&open);
                }
                card.append(&buttons);
            }
            RequestKind::Question {
                id,
                text,
                choices,
                multi_select,
            } => {
                let question = gtk::Label::builder()
                    .label(crate::markdown::markup(text))
                    .use_markup(true)
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .build();
                question.add_css_class("request-text");
                card.append(&question);
                if choices.is_empty() || *multi_select {
                    let answer = crate::design::button("Answer…", crate::design::Kind::Primary);
                    answer.add_css_class("allow");
                    answer.set_halign(gtk::Align::End);
                    let window = self.clone();
                    let key = request.key.clone();
                    answer.connect_clicked(move |_| window.open(&key));
                    card.append(&answer);
                } else {
                    for (index, choice) in (0u32..).zip(choices) {
                        let button = gtk::Button::with_label(choice);
                        button.add_css_class("choice");
                        let window = self.clone();
                        let key = request.key.clone();
                        let id = id.clone();
                        button.connect_clicked(move |button| {
                            button.set_sensitive(false);
                            window.send(
                                key.host_id.clone(),
                                CommandBody::AnswerQuestion {
                                    session_id: key.session_id.clone(),
                                    question_id: id.clone(),
                                    answer: Answer::Choice { index },
                                    images: Vec::new(),
                                    files: Vec::new(),
                                },
                            );
                        });
                        card.append(&button);
                    }
                }
            }
        }
        card
    }

    /// A day's tasks in one card, each opening its session; a task tree's agents fold under
    /// it.
    fn task_card(
        &self,
        tasks: &[Task],
        now: Timestamp,
        open: Option<&SessionKey>,
        unfolded: &HashSet<SessionKey>,
        archived: bool,
    ) -> gtk::ListBox {
        let card = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        card.add_css_class("task-card");
        if archived {
            card.add_css_class("archived");
        }
        // What each row does, by row: open a session, or fold a task tree's agents.
        let mut actions: Vec<RowAction> = Vec::new();
        for task in tasks {
            card.append(&task_row(task, now, open == Some(&task.key), false));
            actions.push(RowAction::Open(task.key.clone()));
            if let Some(state) = task.children_state() {
                let folded = !unfolded.contains(&task.key);
                card.append(&agents_row(&task.title, task.children.len(), state, folded));
                actions.push(RowAction::Fold(task.key.clone()));
                if !folded {
                    for child in &task.children {
                        card.append(&task_row(child, now, open == Some(&child.key), true));
                        actions.push(RowAction::Open(child.key.clone()));
                    }
                }
            }
        }
        let window = self.clone();
        card.connect_row_activated(move |_, row| {
            let action = usize::try_from(row.index())
                .ok()
                .and_then(|at| actions.get(at));
            match action {
                Some(RowAction::Open(key)) => window.open(key),
                Some(RowAction::Fold(parent)) => {
                    {
                        let mut state = window.state.borrow_mut();
                        if !state.unfolded.remove(parent) {
                            state.unfolded.insert(parent.clone());
                        }
                    }
                    window.show_lists();
                }
                None => {}
            }
        });
        card
    }

    /// Asks where a new session runs, then opens its draft there.
    fn new_session(&self) {
        let (machines, sender) = {
            let state = self.state.borrow();
            (state.machines.clone(), state.sender.clone())
        };
        let window = self.clone();
        crate::new_session::dialog(
            &self.window,
            &machines,
            sender,
            Rc::new(move |draft| window.open_draft(draft)),
        );
    }

    /// Opens a new session's empty chat beside the list.
    pub fn open_draft(&self, draft: Draft) {
        let machines = self.state.borrow().machines.clone();
        self.draft.show(draft, &machines);
        if self.main.visible_child_name().as_deref() != Some("tasks") {
            self.state.borrow_mut().section = Section::Board;
            self.main.set_visible_child_name("tasks");
            self.mark_sidebar();
            self.show_lists();
        }
        self.split.set_content(Some(self.draft.page()));
        self.split.set_show_content(true);
    }
}

/// What activating a task card's row does.
enum RowAction {
    /// Opens the session.
    Open(SessionKey),
    /// Shows or hides the agents of this task tree.
    Fold(SessionKey),
}

/// The day a task's last activity falls on, in the local time zone: "Today", "Yesterday", the
/// weekday within a week, else the date.
fn day(at: Timestamp) -> String {
    let Ok(then) = glib::DateTime::from_unix_local(at.as_second()) else {
        return "Earlier".to_owned();
    };
    let Ok(now) = glib::DateTime::now_local() else {
        return "Earlier".to_owned();
    };
    let date = |time: &glib::DateTime| (time.year(), time.day_of_year());
    let days = |time: &glib::DateTime| {
        glib::DateTime::from_local(time.year(), time.month(), time.day_of_month(), 0, 0, 0.0)
            .map(|midnight| midnight.to_unix() / 86_400)
            .unwrap_or_default()
    };
    if date(&then) == date(&now) {
        return "Today".to_owned();
    }
    let ago = days(&now) - days(&then);
    let format = match ago {
        1 => return "Yesterday".to_owned(),
        2..7 => "%A",
        _ if then.year() == now.year() => "%B %-d",
        _ => "%B %-d, %Y",
    };
    then.format(format)
        .map_or_else(|_| "Earlier".to_owned(), |text| text.to_string())
}

/// Welcome, on a device with no machines, as the Mac app's: what herder is, then the way in
/// for someone new, and for someone who already uses it, setting up from their other device
/// with the link it shares. Its two rows, to wire.
// screen: welcome
fn welcome_page() -> (gtk::Widget, gtk::Button, gtk::Button) {
    // One primary action, as the Mac's and iPhone's Welcome.
    use crate::design::{Kind, button};
    let new = button("Get started", Kind::Primary);
    // Linux has no nearby setup: the other device's link, pasted, sets it up.
    let existing = button("Set up from my other device", Kind::Secondary);
    // GNOME's onboarding buttons: wide pills.
    new.add_css_class("pill");
    existing.add_css_class("pill");
    let choices = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .halign(gtk::Align::Center)
        .width_request(280)
        .build();
    choices.append(&new);
    choices.append(&existing);
    let page = adw::StatusPage::builder()
        .icon_name("sh.herder.Herder")
        .title("Welcome to herder")
        .description("Run your coding agents on your own machines, and drive them from anywhere.")
        .child(&choices)
        .vexpand(true)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
    view.set_content(Some(&page));
    (view.upcast(), new, existing)
}

/// Someone new: the machine's install, as Welcome's second step says it. The passkey that makes
/// it yours is made by a herder app on a Mac or iPhone; this computer then signs in to it.
fn new_to_herder(window: &adw::ApplicationWindow) {
    let command = gtk::Label::builder()
        .label("curl -fsSL https://herder.sh/install | sh\nherder service install")
        .selectable(true)
        .xalign(0.0)
        .build();
    command.add_css_class("mono");
    command.add_css_class("card");
    command.set_margin_top(6);
    let dialog = adw::AlertDialog::builder()
        .heading("Install herder on a machine")
        .body(
            "The machine runs your agents: a server, a desktop, or a Mac. Run this there. It \
             prints a herder://own link: open it in the herder app on your Mac or iPhone, which \
             makes it yours with a passkey. Then add this computer from that app.",
        )
        .extra_child(&command)
        .default_response("close")
        .close_response("close")
        .build();
    dialog.add_responses(&[("close", "Close")]);
    dialog.present(Some(window));
}

/// The sorts kept in `file`: the Board's, and a project's list's and Chats'; each the
/// default when not kept.
fn load_sorts(file: &std::path::Path) -> (Sort, Sort) {
    let keys = glib::KeyFile::new();
    if keys.load_from_file(file, glib::KeyFileFlags::NONE).is_err() {
        return (Sort::default(), Sort::default());
    }
    let sort = |key: &str| {
        keys.string("lists", key)
            .ok()
            .and_then(|title| Sort::named(&title))
            .unwrap_or_default()
    };
    (sort("board-sort"), sort("sessions-sort"))
}

/// Keeps the sorts in `file`; a failure only forgets them.
fn save_sorts(file: &std::path::Path, board: Sort, sessions: Sort) {
    let keys = glib::KeyFile::new();
    keys.set_string("lists", "board-sort", board.title());
    keys.set_string("lists", "sessions-sort", sessions.title());
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = keys.save_to_file(file);
}

/// A connection's style class, for its dot.
pub fn connection_class(state: &ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connected => "connected",
        ConnectionState::Connecting => "connecting",
        ConnectionState::Disconnected { .. } => "offline",
    }
}

fn nav_list() -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .build();
    list.add_css_class("navigation-sidebar");
    list
}

/// A sidebar row: an icon and its name.
fn nav_row(icon: &str, name: &str) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.append(&gtk::Image::from_icon_name(icon));
    content.append(
        &gtk::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    gtk::ListBoxRow::builder().child(&content).build()
}

/// A bot's sidebar row under Bots: its name, indented.
fn bot_row(name: &str) -> gtk::ListBoxRow {
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .margin_start(30)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    label.add_css_class("caption");
    gtk::ListBoxRow::builder().child(&label).build()
}

/// A project's sidebar row: its tile and its name.
fn project_row(name: &str) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.append(&tile(name));
    content.append(
        &gtk::Label::builder()
            .label(name)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build(),
    );
    gtk::ListBoxRow::builder().child(&content).build()
}

/// A project's tile: its initial on a colour of its own.
pub fn tile(name: &str) -> gtk::Label {
    let initial = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .map_or_else(|| "·".to_owned(), |c| c.to_uppercase().to_string());
    let label = gtk::Label::new(Some(&initial));
    label.add_css_class("tile");
    let hash = name.bytes().fold(0usize, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(byte.into())
    });
    label.add_css_class(&format!("tile-{}", hash % crate::theme::TILES.len()));
    label.set_valign(gtk::Align::Center);
    label
}

/// A section heading, in sentence case.
fn heading(text: &str) -> gtk::Label {
    let label = gtk::Label::builder().label(text).xalign(0.0).build();
    label.add_css_class("section-heading");
    label
}

/// A session's state as a glyph plus a colour, never a colour alone.
pub fn glyph(status: SessionStatus, waiting: bool) -> gtk::Label {
    let (text, class, words) = match status {
        _ if waiting => ("!", "needs", "Needs you"),
        SessionStatus::NeedsYou => ("!", "needs", "Needs you"),
        SessionStatus::Running => ("", "running", "Running"),
        SessionStatus::WaitingForCapacity => ("", "capacity", "Waiting for capacity"),
        SessionStatus::Error => ("×", "error", "Failed"),
        SessionStatus::NeedsLogin => ("!", "error", "Needs a login"),
        SessionStatus::Archived => ("", "archived", "Archived"),
        SessionStatus::Moved => ("→", "moved", "Moved"),
        SessionStatus::Idle | SessionStatus::Unknown => ("", "idle", "Idle"),
    };
    let label = gtk::Label::new(Some(text));
    label.add_css_class("glyph");
    label.add_css_class(class);
    label.set_tooltip_text(Some(words));
    label.set_valign(gtk::Align::Start);
    label.set_halign(gtk::Align::Center);
    label
}

/// A task's row: its glyph, title and age; what it is doing; its project, branch and machine.
// screen: task-row
fn task_row(task: &Task, now: Timestamp, open: bool, child: bool) -> gtk::ListBoxRow {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("task-row");
    if child {
        row.add_css_class("child");
    }
    let glyph_box = gtk::Box::builder().width_request(18).build();
    glyph_box.append(&glyph(task.status, task.waiting));
    row.append(&glyph_box);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = gtk::Label::builder()
        .label(&task.title)
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    title.add_css_class("row-title");
    top.append(&title);
    if let Some(at) = task.at {
        let age = gtk::Label::new(Some(&lists::age(at, now)));
        age.add_css_class("meta");
        top.append(&age);
    }
    text.append(&top);
    // What the session is about, under its title.
    if let Some(summary) = task.summary.as_ref().filter(|summary| !summary.is_empty()) {
        let summary = gtk::Label::builder()
            .label(summary)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        summary.add_css_class("summary");
        summary.add_css_class("dim-label");
        text.append(&summary);
    }
    if !task.activity.is_empty() {
        let activity = gtk::Label::builder()
            .label(&task.activity)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .build();
        activity.add_css_class("activity");
        if task.waiting {
            activity.add_css_class("attention");
        }
        text.append(&activity);
    }
    if !child {
        let meta = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if let Some(origin) = &task.origin {
            let line = gtk::Label::new(Some(origin));
            line.add_css_class("meta");
            meta.append(&line);
        } else if let Some(project) = &task.project {
            meta.append(&tile(project));
            let name = gtk::Label::new(Some(project));
            name.add_css_class("meta");
            meta.append(&name);
        }
        if !task.branch.is_empty() {
            if task.project.is_some() || task.origin.is_some() {
                let dot = gtk::Label::new(Some("·"));
                dot.add_css_class("meta");
                meta.append(&dot);
            }
            let branch = gtk::Label::builder()
                .label(&task.branch)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build();
            branch.add_css_class("branch");
            meta.append(&branch);
        }
        let machine = gtk::Label::builder()
            .label(&task.machine)
            .xalign(1.0)
            .hexpand(true)
            .build();
        machine.add_css_class("meta");
        meta.append(&machine);
        text.append(&meta);
    }
    row.append(&text);
    let widget = gtk::ListBoxRow::builder().child(&row).build();
    if open {
        widget.add_css_class("open");
    }
    widget.set_tooltip_text(Some(&task.title));
    widget
}

/// The line under a task tree: how many agents it has and how they stand; it folds them.
fn agents_row(title: &str, count: usize, state: &str, folded: bool) -> gtk::ListBoxRow {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.add_css_class("agents-row");
    let fold = gtk::Label::new(Some(if folded { "›" } else { "⌄" }));
    fold.add_css_class("meta");
    row.append(&fold);
    let label = gtk::Label::builder()
        .label(if count == 1 {
            "1 agent".to_owned()
        } else {
            format!("{count} agents")
        })
        .xalign(0.0)
        .hexpand(true)
        .build();
    label.add_css_class("meta");
    row.append(&label);
    let state_label = gtk::Label::new(Some(state));
    state_label.add_css_class("agents-state");
    state_label.add_css_class(match state {
        "Needs you" => "attention",
        "Running" => "running",
        _ => "done",
    });
    row.append(&state_label);
    let widget = gtk::ListBoxRow::builder().child(&row).build();
    widget.set_tooltip_text(Some(&format!("Agents of {title}")));
    widget
}

#[cfg(test)]
impl MainWindow {
    pub fn set_size(&self, width: i32, height: i32) {
        self.window.set_default_size(width, height);
    }

    pub fn root(&self) -> adw::ApplicationWindow {
        self.window.clone()
    }

    /// Redraws the lists now rather than after the pause.
    pub fn flush(&self) {
        self.show_lists();
    }

    /// Picks `section`, as its sidebar row does.
    pub fn pick_for_test(&self, section: Section) {
        self.pick(section);
    }

    pub fn session_view(&self) -> &SessionView {
        &self.session_view
    }

    pub fn scroll_to_end(&self) {
        self.session_view.scroll_to_end();
    }

    /// Every label's text in the list pane, in order.
    pub fn list_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        collect_labels(self.list.upcast_ref(), &mut texts);
        texts
    }

    /// Every label's text in the sidebar, in order.
    pub fn sidebar_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        for list in [&self.sections, &self.bots, &self.chats, &self.projects] {
            collect_labels(list.upcast_ref(), &mut texts);
        }
        collect_labels(self.footer_label.upcast_ref(), &mut texts);
        texts
    }

    pub fn list_title(&self) -> (String, String) {
        (
            self.list_title.label().to_string(),
            self.list_status.label().to_string(),
        )
    }

    pub fn search_for(&self, text: &str) {
        self.search.set_text(text);
        self.show_lists();
    }

    /// Clicks the list pane's button labelled `label`, the first there is.
    pub fn click(&self, label: &str) {
        fn find(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(button) = widget.downcast_ref::<gtk::Button>()
                    && button.label().as_deref() == Some(label)
                {
                    return Some(button.clone());
                }
                if let Some(found) = find(&widget, label) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        find(self.list.upcast_ref(), label)
            .expect("the button")
            .emit_clicked();
    }

    /// Activates the task row titled `title`, as a click does.
    pub fn activate_row(&self, title: &str) {
        fn find(widget: &gtk::Widget, title: &str) -> Option<gtk::ListBoxRow> {
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(row) = widget.downcast_ref::<gtk::ListBoxRow>()
                    && row.tooltip_text().as_deref() == Some(title)
                {
                    return Some(row.clone());
                }
                if let Some(found) = find(&widget, title) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        find(self.list.upcast_ref(), title)
            .expect("the task's row")
            .emit_activate();
    }

    /// The new session's page.
    pub fn draft_page(&self) -> &DraftPage {
        &self.draft
    }

    /// Whether the session pane shows a new session's draft.
    pub fn shows_draft(&self) -> bool {
        self.split.content().as_ref() == Some(self.draft.page())
    }

    /// Shows the list rather than the session, as Back does on a narrow window.
    pub fn show_list(&self) {
        self.split.set_show_content(false);
    }

    /// Whether the session pane shows a session.
    pub fn shows_session(&self) -> bool {
        self.split.content().as_ref() == Some(self.session_view.page())
    }

    /// Opens the Scheduled jobs of `hub` on Integrations, as its row does.
    pub fn open_jobs_for_test(&self, hub: &HostId) {
        self.integrations.open_jobs(hub);
    }

    /// Opens `tracker` on `hub` on Integrations, as its hub's row does.
    #[cfg(test)]
    pub fn open_tracker_for_test(&self, hub: &HostId, tracker: herder_protocol::Tracker) {
        self.integrations.pop_to_root();
        self.integrations.open_tracker_on(hub, tracker);
    }

    /// Opens addresses with `open` in place of the browser, on Integrations.
    #[cfg(test)]
    pub fn set_open_url_for_test(&self, open: crate::trackers::OpenUrl) {
        self.tasks.set_open_url(Rc::clone(&open));
        self.integrations.set_open_url(open);
    }

    /// Opens the Personal agent on Integrations, as its row does.
    pub fn open_personal_agent_for_test(&self) {
        self.integrations.open_personal_agent();
    }

    /// Every label's text on Tasks, in order.
    #[cfg(test)]
    pub fn tasks_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        collect_labels(self.tasks.widget().upcast_ref(), &mut texts);
        texts
    }

    /// Tasks' page, to find its buttons and rows.
    #[cfg(test)]
    pub fn tasks_page_for_test(&self) -> gtk::Widget {
        self.tasks.widget().clone().upcast()
    }

    /// The shown project's count of its open agent tasks, while it shows.
    #[cfg(test)]
    pub fn project_tasks_for_test(&self) -> Option<gtk::Button> {
        self.project_tasks
            .is_visible()
            .then(|| self.project_tasks.clone())
    }

    /// The section the window shows.
    #[cfg(test)]
    pub fn section_for_test(&self) -> Section {
        self.state.borrow().section.clone()
    }

    /// Shows Hub's `section`, as its switcher does.
    #[cfg(test)]
    pub fn hub_section_for_test(&self, section: crate::hub::Section) {
        self.hub.show_section(section);
    }

    /// Every label's text on Hub, or the machine's page it shows, in order.
    pub fn hub_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        if let Some(page) = self.hub.widget().visible_page() {
            collect_labels(page.upcast_ref(), &mut texts);
        }
        texts
    }

    /// Every label's text on Integrations, or the bot's page it shows, in order.
    pub fn integrations_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        if let Some(page) = self.integrations.widget().visible_page() {
            collect_labels(page.upcast_ref(), &mut texts);
        }
        texts
    }

    /// The page Integrations shows: itself, or a bot's or web artifacts' page.
    pub fn integrations_page_for_test(&self) -> Option<adw::NavigationPage> {
        self.integrations.widget().visible_page()
    }

    /// Back to Integrations from a bot's page.
    pub fn integrations_pop_for_test(&self) {
        self.integrations.pop_to_root();
    }

    /// Goes back from Integrations' open page, as its back button does.
    pub fn integrations_back_for_test(&self) {
        self.integrations.widget().pop();
    }

    /// Opens the bot's page from Integrations, as its row does.
    pub fn open_bot(&self, host_id: &HostId, bot_id: &herder_protocol::BotId) {
        self.integrations.open(host_id, bot_id);
    }

    /// Integrations' rows, on it or the bot's page it shows.
    pub fn integrations_rows(&self) -> Vec<adw::PreferencesRow> {
        let mut rows = Vec::new();
        if let Some(page) = self.integrations.widget().visible_page() {
            find_all(page.upcast_ref(), &mut rows);
        }
        rows
    }

    /// The row of Integrations, or of the page it shows, that is named `name`: by its title,
    /// or by the name it draws itself (`design::status_row`).
    pub fn integrations_row(&self, name: &str) -> Option<adw::PreferencesRow> {
        self.integrations_rows().into_iter().find(|row| {
            if row.title() == name {
                return true;
            }
            let mut texts = Vec::new();
            collect_labels(row.upcast_ref(), &mut texts);
            texts.first().is_some_and(|first| first == name)
        })
    }

    /// Opens a hub's page from Hub, as its row does.
    pub fn open_hub_for_test(&self, host_id: &HostId) {
        self.pick(Section::Hub);
        self.hub.open_hub(host_id);
    }

    /// Every label's text, and every entry's, on the page Hub shows.
    pub fn hub_page_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        if let Some(page) = self.hub.widget().visible_page() {
            collect_labels(page.upcast_ref(), &mut texts);
            let mut entries: Vec<adw::EntryRow> = Vec::new();
            find_all(page.upcast_ref(), &mut entries);
            texts.extend(entries.iter().map(|entry| entry.text().to_string()));
        }
        texts
    }

    /// The page Hub shows: itself, or a page it opened.
    pub fn hub_page_for_test(&self) -> Option<adw::NavigationPage> {
        self.hub.widget().visible_page()
    }

    /// Back to Hub from a page it opened.
    pub fn hub_pop_to_root_for_test(&self) {
        self.hub.pop_to_root();
    }

    /// Opens the machine's page from Hub, as its row does.
    pub fn open_machine(&self, host_id: &HostId) {
        self.hub.open(host_id);
    }

    /// Scrolls Hub's open page to `y`, kept in bounds; whether it moved.
    pub fn hub_scroll_to(&self, y: f64) -> bool {
        let Some(page) = self.hub.widget().visible_page() else {
            return false;
        };
        let mut scrolled: Vec<gtk::ScrolledWindow> = Vec::new();
        find_all(page.upcast_ref(), &mut scrolled);
        let Some(adjustment) = scrolled.first().map(gtk::ScrolledWindow::vadjustment) else {
            return false;
        };
        let before = adjustment.value();
        adjustment.set_value(y.min(adjustment.upper() - adjustment.page_size()));
        adjustment.value() != before
    }

    /// Hub's rows, by title.
    pub fn hub_rows(&self) -> Vec<adw::PreferencesRow> {
        let mut rows = Vec::new();
        if let Some(page) = self.hub.widget().visible_page() {
            find_all(page.upcast_ref(), &mut rows);
        }
        rows
    }

    /// The buttons whose tooltip is `tooltip` on Hub or the machine's page it shows, in
    /// order.
    pub fn machines_buttons(&self, tooltip: &str) -> Vec<gtk::Button> {
        let mut buttons = Vec::new();
        if let Some(page) = self.hub.widget().visible_page() {
            find_all(page.upcast_ref(), &mut buttons);
        }
        buttons.retain(|button: &gtk::Button| button.tooltip_text().as_deref() == Some(tooltip));
        buttons
    }

    /// Every label's text over the whole window, dialogs and toasts too.
    pub fn window_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        collect_labels(self.window.upcast_ref(), &mut texts);
        texts
    }

    /// The dialog the window shows.
    pub fn dialog(&self) -> adw::AlertDialog {
        let mut dialogs = Vec::new();
        find_all(self.window.upcast_ref(), &mut dialogs);
        dialogs.pop().expect("a dialog")
    }

    /// Activates the window's action `name`, as its shortcut or menu item does.
    pub fn act(&self, name: &str) {
        WidgetExt::activate_action(&self.window, name, None).expect("the action");
    }

    /// What the main pane shows: `tasks`, `hub` or `integrations`.
    pub fn main_page(&self) -> String {
        self.main
            .visible_child_name()
            .unwrap_or_default()
            .to_string()
    }

    pub fn shows_sidebar(&self) -> bool {
        self.shell.shows_sidebar()
    }

    pub fn skills(&self) -> &SkillsPage {
        &self.skills
    }

    /// Opens the shown project's settings, as its button does.
    pub fn open_project_settings_for_test(&self) -> ProjectSettings {
        self.project_settings.emit_clicked();
        self.state
            .borrow()
            .project_settings
            .clone()
            .expect("the project's settings")
    }

    /// Picks `sort` from the list's sort menu.
    #[cfg(test)]
    pub fn sort_for_test(&self, sort: Sort) {
        WidgetExt::activate_action(&self.window, "win.sort", Some(&sort.title().to_variant()))
            .expect("the sort action");
    }

    /// The sort menu's tooltip, when it shows.
    #[cfg(test)]
    pub fn sort_menu(&self) -> Option<String> {
        self.sort_button.get_visible().then(|| {
            self.sort_button
                .tooltip_text()
                .unwrap_or_default()
                .to_string()
        })
    }

    /// Opens the sort menu, for its screenshot.
    #[cfg(test)]
    pub fn open_sort_menu(&self) {
        self.sort_button.popup();
    }

    /// The sort menu's popover.
    #[cfg(test)]
    pub fn sort_popover(&self) -> gtk::Popover {
        self.sort_button.popover().expect("the sort menu")
    }

    /// The stalled-work line, when it shows.
    #[cfg(test)]
    pub fn stalled_work(&self) -> Option<String> {
        self.footer
            .get_visible()
            .then(|| self.footer_label.label().to_string())
    }

    /// Clicks the stalled-work line.
    #[cfg(test)]
    pub fn open_stalled_work(&self) {
        self.footer.emit_clicked();
    }

    /// What the window's main area shows: `tasks`, `hub` or `integrations`.
    #[cfg(test)]
    pub fn main_shown(&self) -> Option<String> {
        self.main.visible_child_name().map(|name| name.to_string())
    }

    /// Whether the demo's band shows, and whether the splash does.
    #[cfg(test)]
    pub fn banners(&self) -> (bool, bool) {
        (self.demo_banner.is_revealed(), self.splash.shown())
    }

    /// Clicks the demo band's Leave demo.
    #[cfg(test)]
    pub fn leave_demo(&self) {
        self.demo_banner.emit_by_name::<()>("button-clicked", &[]);
    }

    /// Whether the window shows Welcome rather than the fleet.
    pub fn shows_welcome(&self) -> bool {
        self.outer.visible_child_name().as_deref() == Some("welcome")
    }

    /// Clicks Welcome's button labelled `title`.
    pub fn welcome_choose(&self, title: &str) {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        if let Some(welcome) = self.outer.child_by_name("welcome") {
            find_all(&welcome, &mut buttons);
        }
        buttons
            .into_iter()
            .find(|button| button.label().as_deref() == Some(title))
            .expect("the button")
            .emit_clicked();
    }

    /// Answers the dialog the window shows with `response`, as its button does.
    pub fn respond(&self, response: &str) {
        let mut dialogs = Vec::new();
        find_all(self.window.upcast_ref(), &mut dialogs);
        let dialog: &adw::AlertDialog = dialogs.last().expect("a dialog");
        let (signal, detail) = glib::subclass::SignalId::parse_name(
            &format!("response::{response}"),
            adw::AlertDialog::static_type(),
            false,
        )
        .expect("the response signal");
        dialog.emit_with_details::<()>(signal, detail.expect("a detail"), &[&response]);
        dialog.close();
    }
}

#[cfg(test)]
pub fn find_all_for_test<W: IsA<gtk::Widget>>(widget: &gtk::Widget, out: &mut Vec<W>) {
    find_all(widget, out);
}

#[cfg(test)]
fn find_all<W: IsA<gtk::Widget>>(widget: &gtk::Widget, out: &mut Vec<W>) {
    if let Some(found) = widget.downcast_ref::<W>() {
        out.push(found.clone());
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        find_all(&widget, out);
        child = widget.next_sibling();
    }
}

#[cfg(test)]
pub fn collect_labels_for_test(widget: &gtk::Widget, out: &mut Vec<String>) {
    collect_labels(widget, out);
}

#[cfg(test)]
fn collect_labels(widget: &gtk::Widget, out: &mut Vec<String>) {
    // As a person reads it: without the joiners and break points that keep a name whole
    // (`design::unbroken`), and only the text a `NameLabel` shows, not its other way.
    if let Some(label) = widget.downcast_ref::<gtk::Label>()
        && label.is_visible()
        && !label.label().is_empty()
    {
        out.push(
            label
                .label()
                .chars()
                .filter(|c| !matches!(c, '\u{2060}' | '\u{200B}'))
                .collect(),
        );
    }
    let name = widget.is::<crate::name_label::NameLabel>();
    let mut child = widget.first_child();
    while let Some(widget) = child {
        if widget.is_visible() && (!name || widget.is_child_visible()) {
            collect_labels(&widget, out);
        }
        child = widget.next_sibling();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use herder_protocol::{CommandResult, EventBody};

    use super::*;
    use crate::lists::tests::{approval, created, fleet, key, update};
    use crate::screenshots::settle;

    fn open() -> (MainWindow, Rc<RefCell<Vec<CommandBody>>>) {
        adw::init().expect("libadwaita initializes");
        let window = MainWindow::new(None);
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&sent);
        window.set_sender(Rc::new(move |_, command| {
            log.borrow_mut().push(command);
            Box::pin(async { Ok(CommandResult::Applied) })
        }));
        window.present();
        (window, sent)
    }

    /// The fleet as the window takes it: the machines, then each session's events.
    fn show_fleet(window: &MainWindow) {
        let (machines, _) = fleet();
        window.show_machines(&machines);
        window.apply(
            &key("h1", "s1"),
            &update(
                "s1",
                vec![
                    created("/src/api", "herder/api"),
                    approval("a1", "Run cargo test"),
                ],
            ),
        );
        window.apply(
            &key("h2", "s4"),
            &update("s4", vec![created("/src/api", "herder/old")]),
        );
        window.flush();
    }

    /// Opening a session tells the client the window shows it, and that the machine of the
    /// one open before shows none, once.
    #[gtk::test]
    fn opening_a_session_tells_the_client_which_one_is_shown() {
        let (window, _) = open();
        let told = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&told);
        window.set_show(Rc::new(move |host_id, session_ids| {
            log.borrow_mut().push((host_id, session_ids));
        }));
        show_fleet(&window);
        let (s1, s4) = (key("h1", "s1"), key("h2", "s4"));
        window.open(&s1);
        window.open(&s1);
        window.open(&s4);
        let shows = |host: &str, sessions: &[&SessionKey]| {
            let sessions = sessions.iter().map(|key| key.session_id.clone()).collect();
            (HostId::new(host), sessions)
        };
        assert_eq!(
            *told.borrow(),
            vec![shows("h1", &[&s1]), shows("h1", &[]), shows("h2", &[&s4])]
        );
    }

    /// A session opened before its journal replayed as far as its machine lists asks once for
    /// its latest events and shows them, saying the earlier ones load, until the replay
    /// reaches them; then the whole transcript shows, each message once.
    #[gtk::test]
    fn a_session_opened_mid_replay_shows_its_latest_events_until_the_replay_reaches_them() {
        adw::init().expect("libadwaita initializes");
        let window = MainWindow::new(None);
        let said = |text: &str| {
            crate::session::tests::item(
                "m40",
                herder_protocol::ItemBody::AssistantMessage {
                    text: text.to_owned(),
                },
            )
        };
        // The whole journal: the session's start, 38 answers, then the latest.
        let mut bodies = vec![created("/src/api", "herder/api")];
        bodies.extend((2..40).map(|n| {
            crate::session::tests::item(
                &format!("m{n}"),
                herder_protocol::ItemBody::AssistantMessage {
                    text: format!("Answer {n}."),
                },
            )
        }));
        bodies.push(said("The latest answer."));
        let journal = update("s1", bodies);
        let latest = journal.events[38..].to_vec();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&sent);
        window.set_sender(Rc::new(move |_, command| {
            log.borrow_mut().push(command);
            let events = latest.clone();
            Box::pin(async move { Ok(CommandResult::LatestEvents { events }) })
        }));
        window.present();
        let (mut machines, _) = fleet();
        machines[0].sessions[0].head_seq = 40;
        window.show_machines(&machines);
        let s1 = key("h1", "s1");
        window.apply(
            &s1,
            &SessionUpdate {
                events: journal.events[..1].to_vec(),
                streaming: Vec::new(),
            },
        );
        window.open(&s1);
        settle(Duration::from_millis(50));
        let asked = CommandBody::GetLatestEvents {
            session_id: s1.session_id.clone(),
        };
        assert_eq!(*sent.borrow(), std::slice::from_ref(&asked));
        let view = window.session_view();
        assert!(view.loading_earlier());
        let texts = view.transcript_texts();
        assert!(
            texts.iter().any(|t| t.contains("The latest answer.")),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|t| t.contains("Answer 38.")), "{texts:?}");

        window.apply(
            &s1,
            &SessionUpdate {
                events: journal.events[1..].to_vec(),
                streaming: Vec::new(),
            },
        );
        window.open(&s1);
        settle(Duration::from_millis(50));
        assert!(!view.loading_earlier());
        let texts = view.transcript_texts();
        let latest = texts
            .iter()
            .filter(|t| t.contains("The latest answer."))
            .count();
        assert_eq!(latest, 1, "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("Answer 38.")), "{texts:?}");
        // Asked once.
        assert_eq!(*sent.borrow(), [asked]);
    }

    #[gtk::test]
    fn the_sidebar_lists_the_sections_then_chats_and_the_projects() {
        let (window, _) = open();
        show_fleet(&window);
        let texts = window.sidebar_texts();
        // The sections, then Chats and the projects, with no counts.
        assert_eq!(
            texts,
            [
                "Sessions",
                "Tasks",
                "Hub",
                "Skills",
                // An owner of a machine sees Integrations.
                "Integrations",
                "Bots",
                "Chats",
                "A",
                "api",
                "W",
                "web",
            ]
        );
        assert_eq!(
            window.list_title(),
            (
                "Sessions".to_owned(),
                "1 waiting for you · 1 working".to_owned()
            )
        );
    }

    #[gtk::test]
    fn the_board_shows_requests_then_tasks_by_day_and_archived_folded() {
        let (window, sent) = open();
        show_fleet(&window);
        let texts = window.list_texts();
        let at = |text: &str| texts.iter().position(|t| t == text);
        assert!(at("Requests  1") < at("Title of s1"), "{texts:?}");
        assert!(texts.contains(&"Run cargo test".to_owned()));
        assert!(texts.contains(&"herder/api".to_owned()));
        assert!(texts.contains(&"1 agent".to_owned()));
        assert!(texts.contains(&"Archived · 1".to_owned()));
        // Folded: neither the child nor the archived task shows.
        assert!(!texts.contains(&"write the tests".to_owned()));
        assert!(!texts.contains(&"Title of s4".to_owned()));
        window.activate_row("Agents of Title of s1");
        assert!(window.list_texts().contains(&"write the tests".to_owned()));
        window.activate_row("Agents of Title of s1");
        assert!(!window.list_texts().contains(&"write the tests".to_owned()));
        window.click("Allow");
        settle(Duration::from_millis(50));
        assert!(matches!(
            sent.borrow().last(),
            Some(CommandBody::AnswerApproval {
                decision: ApprovalDecision::Allow,
                ..
            })
        ));
    }

    #[gtk::test]
    fn a_task_opens_beside_the_list_and_sections_filter_it() {
        let (window, _) = open();
        show_fleet(&window);
        assert!(!window.shows_session());
        window.activate_row("Title of s1");
        assert!(window.shows_session());
        assert_eq!(window.session_view().key(), Some(key("h1", "s1")));
        window.pick_for_test(Section::Chats);
        let texts = window.list_texts();
        assert!(texts.contains(&"Title of s3".to_owned()), "{texts:?}");
        assert!(!texts.contains(&"Title of s1".to_owned()));
        window.pick_for_test(Section::Board);
        window.search_for("tests");
        assert!(window.list_texts().contains(&"Title of s1".to_owned()));
        window.search_for("nothing like it");
        assert!(!window.list_texts().contains(&"Title of s1".to_owned()));
    }

    #[gtk::test]
    fn the_list_follows_live_changes() {
        let (window, _) = open();
        show_fleet(&window);
        window.apply(
            &key("h1", "s1"),
            &update(
                "s1",
                vec![EventBody::ApprovalResolved {
                    approval_id: herder_protocol::ApprovalId::new("a1"),
                    decision: herder_protocol::ApprovalOutcome::Allow,
                    answered_by: herder_protocol::Answerer::User,
                }],
            ),
        );
        window.flush();
        let texts = window.list_texts();
        assert!(
            !texts.iter().any(|t| t.starts_with("Requests")),
            "{texts:?}"
        );
        assert_eq!(window.list_title().1, "1 working");
    }

    #[gtk::test]
    fn a_device_with_no_machines_shows_welcome_and_signs_in_from_it() {
        let (window, _) = open();
        window.set_ops(Rc::new(NoOps));
        window.present();
        window.show_machines(&[]);
        assert!(window.shows_welcome());
        let texts = window.window_texts();
        for wanted in [
            "Welcome to herder",
            "Run your coding agents on your own machines, and drive them from anywhere.",
            "Get started",
            "Set up from my other device",
        ] {
            assert!(texts.iter().any(|t| t == wanted), "{wanted} in {texts:?}");
        }
        // Someone who uses herder signs in with a link or a code an app of theirs approves.
        window.welcome_choose("Set up from my other device");
        settle(Duration::from_millis(50));
        assert!(window.window_texts().iter().any(|t| t == "Add machine"));
        // Someone new installs herder on a machine first.
        window.welcome_choose("Get started");
        settle(Duration::from_millis(50));
        let texts = window.window_texts();
        assert!(
            texts.iter().any(|t| t == "Install herder on a machine"),
            "{texts:?}"
        );
        // A link opened with the app fills in Add a machine.
        window.open_link("herder://fleet?x");
        settle(Duration::from_millis(50));
        let mut entries: Vec<gtk::Entry> = Vec::new();
        // Dialogs stack: the window has all three.
        find_all(window.window.upcast_ref(), &mut entries);
        assert!(entries.iter().any(|e| e.text() == "herder://fleet?x"));
        // Once a machine is added, the fleet shows.
        let (machines, _) = fleet();
        window.show_machines(&machines);
        assert!(!window.shows_welcome());
    }

    struct NoOps;

    impl MachineOps for NoOps {
        fn reconnect(&self, _: HostId) {}
        fn rename(&self, _: HostId, _: String) -> Result<(), String> {
            Ok(())
        }
        fn forget(&self, _: HostId) -> Result<(), String> {
            Ok(())
        }
        fn log_in(
            &self,
            _: herder_client_core::FleetMachine,
            _: Box<dyn Fn(String)>,
            _: Box<dyn FnOnce(Result<String, crate::machines::Failed>)>,
        ) {
        }
        fn share(&self, _: Box<dyn FnOnce(Result<herder_client_core::FleetLink, String>)>) {}
        fn install_provider(
            &self,
            _: HostId,
            _: herder_protocol::Provider,
            _: Box<dyn FnOnce(Result<(), String>)>,
        ) {
        }
        fn set_addresses(&self, _: HostId, _: Vec<String>) -> Result<(), String> {
            Ok(())
        }
        fn connect_through(&self, _: HostId, _: String, _: Box<dyn FnOnce(Result<(), String>)>) {}
        fn set_route(
            &self,
            _: HostId,
            _: String,
            _: herder_client_core::RouteChoice,
        ) -> Result<(), String> {
            Ok(())
        }
        fn wireguard_tunnels(&self) -> Vec<herder_client_core::WireGuardTunnel> {
            Vec::new()
        }
        fn import_wireguard(&self, _: String, _: String) -> Result<(), String> {
            Ok(())
        }
        fn remove_wireguard(&self, _: String) -> Result<(), String> {
            Ok(())
        }
        fn set_address_headers(
            &self,
            _: HostId,
            _: String,
            _: std::collections::HashMap<String, String>,
        ) -> Result<(), String> {
            Ok(())
        }
        fn front_door_sign_in(
            &self,
            _: HostId,
            _: String,
            _: Box<dyn FnOnce(String)>,
            _: Box<dyn FnOnce(Result<(), String>)>,
        ) {
        }
    }

    /// The Board sorted by creation by default; its menu re-sorts it, a project's list and
    /// Chats keep a sort of their own, and Hub has none.
    #[gtk::test]
    fn the_sort_menu_orders_each_list() {
        let (window, _) = open();
        show_fleet(&window);
        assert_eq!(
            window.sort_menu().as_deref(),
            Some("Sort the list: Created")
        );
        window.sort_for_test(Sort::Project);
        assert_eq!(
            window.sort_menu().as_deref(),
            Some("Sort the list: Project")
        );
        // A section a project, titled with its name.
        assert!(
            window.list_texts().iter().any(|t| t == "api"),
            "{:?}",
            window.list_texts()
        );
        window.pick_for_test(Section::Chats);
        assert_eq!(
            window.sort_menu().as_deref(),
            Some("Sort the list: Created")
        );
        window.sort_for_test(Sort::Name);
        window.pick_for_test(Section::Board);
        assert_eq!(
            window.sort_menu().as_deref(),
            Some("Sort the list: Project")
        );
        window.pick_for_test(Section::Hub);
        assert_eq!(window.sort_menu(), None);
    }

    /// Hub opens on its Overview each time it is picked, not on the section last left.
    #[gtk::test]
    fn hub_opens_on_its_overview() {
        let (window, _) = open();
        show_fleet(&window);
        window.pick_for_test(Section::Hub);
        window.hub_section_for_test(crate::hub::Section::Providers);
        window.flush();
        assert!(window.hub_texts().iter().any(|t| t == "Provider accounts"));
        window.pick_for_test(Section::Board);
        window.pick_for_test(Section::Hub);
        window.flush();
        let texts = window.hub_texts();
        assert!(!texts.iter().any(|t| t == "Provider accounts"), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Remote access"), "{texts:?}");
        // A machine's page left open is closed too.
        let (machines, _) = fleet();
        window.open_machine(&machines[0].host_id);
        window.flush();
        assert!(!window.hub_texts().iter().any(|t| t == "Remote access"));
        window.pick_for_test(Section::Board);
        window.pick_for_test(Section::Hub);
        window.flush();
        let texts = window.hub_texts();
        assert!(texts.iter().any(|t| t == "Remote access"), "{texts:?}");
        // Picked again from inside Hub, too.
        window.hub_section_for_test(crate::hub::Section::Providers);
        window.pick_for_test(Section::Hub);
        window.flush();
        let texts = window.hub_texts();
        assert!(texts.iter().any(|t| t == "Remote access"), "{texts:?}");
    }

    /// The sidebar's foot says nothing while all is well, and names the offline machine
    /// open work waits on, opening its page.
    #[gtk::test]
    fn the_stalled_work_line_names_an_offline_machine_with_open_work() {
        let (window, _) = open();
        show_fleet(&window);
        assert_eq!(window.stalled_work(), None);
        let (mut machines, _) = fleet();
        machines[0].connection = ConnectionState::Disconnected {
            error: "gone".to_owned(),
        };
        window.show_machines(&machines);
        window.flush();
        assert_eq!(
            window.stalled_work().as_deref(),
            Some("box is offline · 1 session waits on it")
        );
        window.open_stalled_work();
        assert_eq!(window.main_shown().as_deref(), Some("hub"));
        assert!(window.hub_texts().iter().any(|t| t == "box"));
        // Its page sits over Machines: Back lands where it's listed.
        window.hub_pop_to_root_for_test();
        window.flush();
        let texts = window.hub_texts();
        assert!(texts.iter().any(|t| t == "Hub and machines"), "{texts:?}");
        // Work stalled on two machines opens Hub's Machines, which lists them both.
        let mut other = machines[0].clone();
        other.host_id = HostId::new("spare");
        other.name = "spare".to_owned();
        for head in &mut other.sessions {
            head.host_id = None;
        }
        machines.push(other);
        window.show_machines(&machines);
        window.flush();
        window.hub_pop_to_root_for_test();
        window.hub_section_for_test(crate::hub::Section::Providers);
        window.open_stalled_work();
        let texts = window.hub_texts();
        assert!(texts.iter().any(|t| t == "Hub and machines"), "{texts:?}");
        assert!(
            texts.iter().any(|t| t == "box") && texts.iter().any(|t| t == "spare"),
            "{texts:?}"
        );
    }

    /// The demo's band says it is one, and Leave demo closes its window; the splash goes once
    /// the machines answered.
    #[gtk::test]
    fn the_demo_band_and_the_splash() {
        let (window, _) = open();
        assert_eq!(window.banners(), (false, false));
        window.show_splash();
        // No machine connects yet: the splash stays.
        let (mut machines, _) = fleet();
        for machine in &mut machines {
            machine.connection = ConnectionState::Connecting;
            machine.sessions.clear();
        }
        window.show_machines(&machines);
        assert_eq!(window.banners(), (false, true));
        show_fleet(&window);
        assert_eq!(window.banners(), (false, false));
        window.set_demo();
        assert_eq!(window.banners(), (true, false));
        window.leave_demo();
        settle(Duration::from_millis(50));
        assert!(!window.root().is_visible());
    }
}
