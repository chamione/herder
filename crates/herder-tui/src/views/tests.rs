//! Snapshots of the main screens, drawn on a test backend from fake client-core state.

use herder_client_core::ConnectionState;
use herder_protocol::{ItemBody, ItemId};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};
use serde_json::json;

use crate::app::Focus;
use crate::app::{App, Effect, Msg};
use crate::fake::{self, added, assistant, item, update};

fn render(app: &mut App, width: u16, height: u16) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| super::draw(frame, app)).unwrap();
    terminal
}

fn press(app: &mut App, code: KeyCode) {
    app.update(key(code));
}

fn key(code: KeyCode) -> Msg {
    Msg::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// `s2` of [`fake::tree`] mid-turn: a prompt, some tool work, and an answer streaming.
pub(super) fn mid_turn() -> App {
    let mut app = fake::tree();
    let events = vec![
        added(
            "i1",
            ItemBody::UserMessage {
                text: "Add a health endpoint and test it.".into(),
                attachments: Vec::new(),
            },
        ),
        added(
            "i2",
            ItemBody::Reasoning {
                text: "The router lives in src/api.rs.".into(),
            },
        ),
        added(
            "i3",
            ItemBody::ToolCall {
                name: "Bash".into(),
                input: json!({"command": "cargo test --workspace", "timeout": 600}),
            },
        ),
        added(
            "i4",
            ItemBody::ToolResult {
                call_id: ItemId::new("i3"),
                output: "running 12 tests\ntest a ... ok\n\ntest result: ok".into(),
                is_error: false,
            },
        ),
        added(
            "i5",
            assistant(
                "## Plan\nI added `GET /health`; it returns 200 with the build version, \
                 so load balancers can probe it.\n- one route\n- one test\n```rust\nfn health() {}\n```",
            ),
        ),
    ];
    fake::feed(&mut app, "h1", "s2", update("s2", 3, events, Vec::new()));
    let streaming = vec![item("i6", assistant("Now the docs: the endpoint is"))];
    fake::feed(&mut app, "h1", "s2", update("s2", 8, Vec::new(), streaming));
    press(&mut app, KeyCode::Enter);
    // Opening lands in the prompt: leave it for NAVIGATE.
    press(&mut app, KeyCode::Esc);
    app
}

/// The herd of the design spec's mockups: on `box`, `app` with `fix-login` (its turn just
/// ended: done), `api` (running, open mid-turn, PR #12) and its tasks `write tests`
/// (running) and `docs` (asking a question), and `infra`'s `k3s` (idle); on `m2`,
/// `herder`'s `p2d-1-design` (running). `claude-main` has used 38% of its 5h window.
pub(super) fn herd() -> App {
    use herder_protocol::{
        Account, AccountId, CiStatus, EventBody, PrState, Provider, SessionStatus, UsageWindow,
    };
    let project = |name: &str| format!("github.com/acme/{name}");
    let sessions = [
        ("h1", "s1", "app", "herder/fix-login", None, None),
        ("h1", "s2", "app", "herder/api", None, None),
        (
            "h1",
            "s3",
            "app",
            "herder/api-tests",
            Some("s2"),
            Some("write tests"),
        ),
        (
            "h1",
            "s4",
            "app",
            "herder/api-docs",
            Some("s2"),
            Some("docs"),
        ),
        ("h2", "s5", "herder", "herder/p2d-1-design", None, None),
        ("h1", "s6", "infra", "herder/k3s", None, None),
    ];
    let mut machines = vec![
        fake::machine("h1", "box", &[]),
        fake::machine("h2", "m2", &[]),
    ];
    for machine in &mut machines {
        for (host, id, name, ..) in &sessions {
            if machine.host_id.as_str() == *host {
                machine.sessions.push(fake::head(id, Some(&project(name))));
            }
        }
    }
    let window = |name: &str, used_percent| UsageWindow {
        window: name.to_owned(),
        used_percent,
        resets_at: None,
    };
    machines[0].accounts = vec![Account {
        config_dir: None,
        account_id: AccountId::new("claude-main"),
        provider: Provider::Claude,
        label: "claude-main".to_owned(),
        email: None,
        usage: vec![window("five_hour", 38.0), window("seven_day", 12.0)],
        fallback: false,
        needs_login: None,
        endpoint: None,
        key_secret: None,
        hub_login: None,
        hub_proxy: false,
        provided_by_hub: None,
    }];
    machines[1].accounts = machines[0].accounts.clone();
    machines[0].resources = Some(fake::host_resources(2));
    machines[0]
        .session_usage
        .insert(herder_protocol::SessionId::new("s2"), fake::session_usage());
    let mut app = App {
        theme: crate::ui::theme::Theme::herder(crate::ui::theme::Mode::Dark),
        // Times the screen shows are counted from a clock that stands still.
        clock: Some(herder_protocol::Timestamp::UNIX_EPOCH),
        ..App::default()
    };
    app.update(Msg::Machines(machines));
    for (host, id, name, branch, parent, task) in sessions {
        let created = fake::created_in(&format!("/home/ann/src/{name}"), branch, parent, task);
        let status = match id {
            "s6" => SessionStatus::Idle,
            _ => SessionStatus::Running,
        };
        let mut bodies = vec![created, fake::status(status)];
        if status == SessionStatus::Running {
            bodies.push(fake::started("turn-1"));
        }
        fake::feed(&mut app, host, id, update(id, 1, bodies, Vec::new()));
    }
    // fix-login's turn ends while another session is in view: done.
    let ended = vec![
        EventBody::TurnCompleted {
            turn_id: herder_protocol::TurnId::new("turn-1"),
            usage: None,
        },
        fake::status(SessionStatus::Idle),
    ];
    fake::feed(&mut app, "h1", "s1", update("s1", 4, ended, Vec::new()));
    let asked = vec![
        fake::question(
            "q1",
            "Which heading level for the API page?",
            &["h2 under Reference", "h1, its own page"],
        ),
        fake::status(SessionStatus::NeedsYou),
    ];
    fake::feed(&mut app, "h1", "s4", update("s4", 4, asked, Vec::new()));
    let mut twelve = fake::pr(12, "Add health endpoint", PrState::Open);
    twelve.ci = CiStatus::Passing;
    fake::feed(
        &mut app,
        "h1",
        "s2",
        update(
            "s2",
            4,
            vec![EventBody::PrLinked { pr: twelve }],
            Vec::new(),
        ),
    );
    let events = vec![
        added(
            "i1",
            ItemBody::UserMessage {
                text: "Add a health endpoint and test it.".into(),
                attachments: Vec::new(),
            },
        ),
        added(
            "i2",
            ItemBody::Reasoning {
                text: "Where the router lives.".into(),
            },
        ),
        added(
            "i3",
            ItemBody::ToolCall {
                name: "Bash".into(),
                input: json!({"command": "cargo test --workspace"}),
            },
        ),
        added(
            "i4",
            ItemBody::ToolResult {
                call_id: ItemId::new("i3"),
                output: "running 12 tests\ntest health::ok ... ok\n\ntest result: ok".into(),
                is_error: false,
            },
        ),
        added(
            "i5",
            assistant(
                "I added `GET /health`; it returns 200 with the build version so load balancers can probe it.",
            ),
        ),
    ];
    fake::feed(&mut app, "h1", "s2", update("s2", 5, events, Vec::new()));
    app.open_key(fake::key("h1", "s2"));
    app
}

#[test]
fn the_shell_reproduces_the_mockups_at_phone_laptop_and_wide_widths() {
    for (width, height) in [(45, 30), (100, 30), (160, 34)] {
        let mut app = herd();
        if width < super::NARROW {
            // A phone gets ASCII only: no symbol a phone font may draw two columns wide.
            let screen = render(&mut app, width, height).backend().to_string();
            assert!(screen.is_ascii(), "{screen}");
        }
        insta::assert_snapshot!(
            format!("shell_{width}x{height}"),
            render(&mut app, width, height).backend()
        );
    }
}

/// [`herd`] with titles: `api` (open) titled automatically and the `docs` task renamed by
/// a user; the other sessions untitled, named by their branch or task.
fn titled_herd() -> App {
    use herder_protocol::{EventBody, TitleSource};
    let mut app = herd();
    let titled = |title: &str, source| EventBody::TitleChanged {
        title: title.to_owned(),
        source,
    };
    let auto = titled("Health endpoint for load balancers", TitleSource::Auto);
    fake::feed(
        &mut app,
        "h1",
        "s2",
        update("s2", 10, vec![auto], Vec::new()),
    );
    let user = titled("API reference page", TitleSource::User);
    fake::feed(
        &mut app,
        "h1",
        "s4",
        update("s4", 6, vec![user], Vec::new()),
    );
    app
}

#[test]
fn titled_and_untitled_sessions_in_the_sidebar_attention_header_and_details() {
    for (width, height) in [(100, 30), (160, 34)] {
        let mut app = titled_herd();
        insta::assert_snapshot!(
            format!("titles_{width}x{height}"),
            render(&mut app, width, height).backend()
        );
    }
    // A phone's switcher lists the attention rows and sessions by title too.
    let mut app = titled_herd();
    app.act(crate::action::Action::GoTo);
    insta::assert_snapshot!("titles_switcher_45x34", render(&mut app, 45, 34).backend());
}

#[test]
fn only_the_details_tell_a_users_title_from_an_automatic_one() {
    let mut app = titled_herd();
    // 100 columns have no details panel; 160 have one.
    let auto = [100, 160].map(|width| render(&mut app, width, 34).backend().to_string());
    // The open session renamed by a user, to the same title.
    let renamed = herder_protocol::EventBody::TitleChanged {
        title: "Health endpoint for load balancers".to_owned(),
        source: herder_protocol::TitleSource::User,
    };
    fake::feed(
        &mut app,
        "h1",
        "s2",
        update("s2", 11, vec![renamed], Vec::new()),
    );
    let user = [100, 160].map(|width| render(&mut app, width, 34).backend().to_string());
    assert_eq!(auto[0], user[0]);
    assert!(auto[1].contains("auto title"), "{}", auto[1]);
    assert!(
        !user[1].contains("auto title") && user[1].contains("renamed"),
        "{}",
        user[1]
    );
}

fn ctrl(c: char) -> Msg {
    Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

#[test]
fn the_phone_switcher_lists_attention_projects_views_and_the_menu() {
    let mut app = herd();
    // The header's switch button, as a tap would press it.
    app.act(crate::action::Action::GoTo);
    insta::assert_snapshot!(render(&mut app, 45, 34).backend());
}

#[test]
fn the_leader_popup_lists_its_keys_over_the_mode_bar() {
    let mut app = herd();
    app.update(ctrl('x'));
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn the_sidebar_collapses_to_glyphs_and_the_details_lay_over_the_main_pane() {
    let mut app = herd();
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    for c in ['b', 'd'] {
        app.update(ctrl('x'));
        press(&mut app, KeyCode::Char(c));
    }
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn a_pending_approval_puts_the_shell_in_approval_mode() {
    for (width, height) in [(45, 30), (100, 30)] {
        let mut app = herd();
        fake::feed(
            &mut app,
            "h1",
            "s2",
            update(
                "s2",
                20,
                vec![fake::approval("a1", "rm -rf target/")],
                Vec::new(),
            ),
        );
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode(), Some(crate::nav::Mode::Approval));
        insta::assert_snapshot!(
            format!("approval_{width}x{height}"),
            render(&mut app, width, height).backend()
        );
    }
}

#[test]
fn no_machines_shows_how_to_pair() {
    let mut app = App::default();
    insta::assert_snapshot!(render(&mut app, 80, 16).backend());
}

#[test]
fn sessions_show_status_and_the_task_tree() {
    let mut app = fake::tree();
    let terminal = render(&mut app, 80, 12);
    insta::assert_snapshot!(terminal.backend());
    // A state is a glyph in its colour: "needs you" stands out.
    let buffer = terminal.backend().buffer();
    let row = |y: u16| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    let y = (0..12).find(|&y| row(y).contains("◉ app · api")).unwrap();
    let x = (0..80).find(|&x| buffer[(x, y)].symbol() == "◉").unwrap();
    assert_eq!(buffer[(x, y)].fg, Color::Yellow);
}

#[test]
fn a_session_streams_its_transcript() {
    let mut app = mid_turn();
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn a_long_transcript_shows_its_end() {
    let mut app = mid_turn();
    insta::assert_snapshot!(render(&mut app, 100, 12).backend());
    // Scrolled to the top, it shows its start.
    press(&mut app, KeyCode::Char('g'));
    let terminal = render(&mut app, 100, 12);
    assert!(
        terminal
            .backend()
            .to_string()
            .contains("Add a health endpoint"),
        "{}",
        terminal.backend()
    );
}

#[test]
fn the_status_line_shows_each_connection() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let mut down = fake::machine("h2", "laptop", &[]);
    down.connection = ConnectionState::Disconnected {
        error: "connection refused".into(),
    };
    let mut up = fake::machine("h3", "ci", &[]);
    up.connection = ConnectionState::Connecting;
    machines.extend([down, up]);
    app.update(Msg::Machines(machines));
    insta::assert_snapshot!(render(&mut app, 100, 10).backend());
}

#[test]
fn a_hub_groups_sessions_by_host_and_marks_offline_ones() {
    let mut app = fake::hub();
    insta::assert_snapshot!(render(&mut app, 120, 10).backend());
    // By project, each session names its host, and an offline one says so.
    press(&mut app, KeyCode::Char('v'));
    insta::assert_snapshot!(render(&mut app, 120, 10).backend());
}

#[test]
fn an_offline_hosts_session_is_read_only_and_offers_the_fork() {
    for (width, height) in [(120, 24), (45, 30)] {
        let mut app = fake::hub();
        app.choose_row(crate::app::Row::Session {
            key: fake::key("v", "s2"),
            depth: 0,
        });
        if width < super::NARROW {
            // The list says since when the host is offline, and its bar offers to fork the
            // selected session.
            let screen = render(&mut app, width, height).backend().to_string();
            // In ASCII, as on a phone.
            assert!(screen.contains("offline - 2h 5m ago"), "{screen}");
            assert!(screen.contains("F fork"), "{screen}");
        }
        press(&mut app, KeyCode::Enter);
        insta::assert_snapshot!(
            format!("offline_session_{width}x{height}"),
            render(&mut app, width, height).backend()
        );
    }
}

#[test]
fn the_fork_dialog_at_three_widths() {
    let mut app = fake::hub();
    app.choose_row(crate::app::Row::Session {
        key: fake::key("v", "s2"),
        depth: 0,
    });
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('F'));
    at_three_widths("fork", &mut app);
    // Paired with devbox as an owner: enter forks it there.
    let mut machines = app.machines.clone();
    machines.push(fake::machine("devbox", "devbox", &[]));
    app.update(Msg::Machines(machines));
    insta::assert_snapshot!("fork_paired", render(&mut app, 100, 24).backend());
}

#[test]
fn the_terminals_list_at_three_widths() {
    let mut app = crate::terminal::app_tests::with_terminals();
    press(&mut app, KeyCode::Char('t'));
    press(&mut app, KeyCode::Char('j'));
    at_three_widths("terminals", &mut app);
}

#[test]
fn the_sessions_prs_tab_at_three_widths() {
    let mut app = fake::with_prs();
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Char('j'));
    at_three_widths("prs_tab", &mut app);
}

#[test]
fn the_accounts_and_fleet_views_show_their_keys_in_the_mode_bar() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('A'));
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(
        screen.contains("n add account  l log in again  d remove  r reconnect  esc back"),
        "{screen}"
    );
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('m'));
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(screen.contains("a add machine  n add account"), "{screen}");
}

#[test]
fn a_moved_session_says_where_it_went_and_is_read_only() {
    let mut app = fake::moved();
    app.choose_row(crate::app::Row::Session {
        key: fake::key("laptop", "s2"),
        depth: 0,
    });
    press(&mut app, KeyCode::Enter);
    insta::assert_snapshot!(render(&mut app, 120, 12).backend());
}

#[test]
fn help_lists_the_keys() {
    let mut app = fake::tree();
    press(&mut app, KeyCode::Char('?'));
    insta::assert_snapshot!(render(&mut app, 80, 36).backend());
}

/// `s2` of [`fake::tree`] open, with `bodies` fed to it from seq 3.
fn open_s2(bodies: Vec<herder_protocol::EventBody>) -> App {
    let mut app = fake::tree();
    fake::feed(&mut app, "h1", "s2", update("s2", 3, bodies, Vec::new()));
    press(&mut app, KeyCode::Enter);
    app
}

#[test]
fn an_approval_is_prompted_and_badged() {
    let mut app = open_s2(vec![
        fake::started("turn-1"),
        added(
            "i1",
            ItemBody::UserMessage {
                text: "Clean the build.".into(),
                attachments: Vec::new(),
            },
        ),
        fake::approval("a1", "Bash: rm -rf target"),
        fake::approval("a2", "Bash: cargo build"),
    ]);
    let terminal = render(&mut app, 100, 20);
    insta::assert_snapshot!(terminal.backend());
    let screen = terminal.backend().to_string();
    assert!(screen.contains("APPROVAL"), "{screen}");
}

#[test]
fn a_prompts_images_show_under_it() {
    let mut app = open_s2(vec![
        fake::started("turn-1"),
        added(
            "i1",
            ItemBody::UserMessage {
                text: "Match the mockup.".into(),
                attachments: vec![
                    herder_protocol::Attachment {
                        attachment_id: herder_protocol::AttachmentId::new("01J9A"),
                        media_type: "image/png".into(),
                        size: 12 * 1024 + 7,
                        name: None,
                    },
                    herder_protocol::Attachment {
                        attachment_id: herder_protocol::AttachmentId::new("01J9B"),
                        media_type: "image/jpeg".into(),
                        size: 3 * 1024 * 1024 / 2,
                        name: None,
                    },
                ],
            },
        ),
    ]);
    let terminal = render(&mut app, 100, 20);
    let screen = terminal.backend().to_string();
    assert!(screen.contains("image 1 · 12 KB"), "{screen}");
    assert!(screen.contains("image 2 · 1.5 MB"), "{screen}");
    insta::assert_snapshot!(terminal.backend());
    // The status bar offers to open or save them.
    app.focus = Focus::Transcript;
    let screen = render(&mut app, 160, 20).backend().to_string();
    assert!(screen.contains("o open images"), "{screen}");
}

#[test]
fn a_prompts_files_show_by_name_and_images_count_without_them() {
    let attachment = |id: &str, size: u64, name: Option<&str>| herder_protocol::Attachment {
        attachment_id: herder_protocol::AttachmentId::new(id),
        media_type: if name.is_some() {
            herder_protocol::FILE_MEDIA_TYPE
        } else {
            "image/png"
        }
        .into(),
        size,
        name: name.map(Into::into),
    };
    let mut app = open_s2(vec![
        fake::started("turn-1"),
        added(
            "i1",
            ItemBody::UserMessage {
                text: "Sum these up.".into(),
                attachments: vec![
                    attachment("01J9A", 2048, Some("report.xlsx")),
                    attachment("01J9B", 1024, None),
                ],
            },
        ),
    ]);
    let screen = render(&mut app, 100, 20).backend().to_string();
    assert!(screen.contains("report.xlsx · 2 KB"), "{screen}");
    assert!(screen.contains("image 1 · 1 KB"), "{screen}");
}

#[test]
fn the_prompt_shows_its_images_as_chips() {
    let mut app = open_s2(vec![]);
    app.focus = Focus::Composer;
    let image = |bytes: usize| herder_protocol::Image {
        media_type: "image/png".into(),
        data: herder_protocol::Bytes(vec![0; bytes]),
    };
    app.update(Msg::Attached {
        word: None,
        result: Ok(image(340 * 1024)),
    });
    app.update(Msg::Attached {
        word: None,
        result: Ok(image(1_258_291)),
    });
    // A third still loading.
    app.compose.loading = 1;
    fake::type_text(&mut app, "why does the sidebar overlap here?");
    for width in [45, 100] {
        let terminal = render(&mut app, width, 20);
        let screen = terminal.backend().to_string();
        assert!(screen.contains("340 KB"), "{screen}");
        insta::assert_snapshot!(format!("prompt_chips_{width}"), terminal.backend());
    }
}

#[test]
fn a_question_lists_its_choices() {
    let mut app = open_s2(vec![
        fake::started("turn-1"),
        fake::question(
            "q1",
            "Which database should the cache use?",
            &["SQLite", "Postgres"],
        ),
    ]);
    insta::assert_snapshot!(render(&mut app, 100, 20).backend());
}

#[test]
fn a_multi_select_question_shows_a_box_per_choice() {
    let mut app = open_s2(vec![
        fake::started("turn-1"),
        fake::multi_select("q1", "Which checks should run?", &["Lint", "Tests", "Docs"]),
    ]);
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::Char('i'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char(' '));
    let terminal = render(&mut app, 100, 36);
    let screen = terminal.backend().to_string();
    assert!(
        screen.contains("[x] Lint") && screen.contains("[x] Tests"),
        "{screen}"
    );
    assert!(
        screen.contains("[ ] Docs") && screen.contains("2 picked"),
        "{screen}"
    );
    insta::assert_snapshot!(terminal.backend());
}

#[test]
fn a_prompt_sent_during_a_turn_shows_queued() {
    let mut app = open_s2(vec![fake::started("turn-1")]);
    let streaming = vec![item("i6", assistant("Working on it"))];
    fake::feed(&mut app, "h1", "s2", update("s2", 4, Vec::new(), streaming));
    press(&mut app, KeyCode::Char('i'));
    fake::type_text(&mut app, "then add docs");
    press(&mut app, KeyCode::Enter);
    fake::type_text(&mut app, "and a changelog entry");
    insta::assert_snapshot!(render(&mut app, 100, 20).backend());
}

/// The text of `terminal`'s screen, row by row.
fn screen(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let width = usize::from(buffer.area.width);
    buffer
        .content
        .chunks(width)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect()
}

#[test]
fn a_sent_prompt_shows_on_the_next_frame_and_its_item_replaces_it() {
    let mut app = open_s2(vec![]);
    fake::type_text(&mut app, "ship the echo");
    press(&mut app, KeyCode::Enter);
    // The very next frame, before the daemon answered.
    insta::assert_snapshot!(render(&mut app, 100, 14).backend());

    app.update(Msg::Sent {
        origin: crate::compose::Origin::Prompt(fake::key("h1", "s2"), "ship the echo".into()),
        result: Ok(herder_protocol::CommandResult::Applied),
    });
    let message = ItemBody::UserMessage {
        text: "ship the echo".into(),
        attachments: Vec::new(),
    };
    let events = vec![fake::started("turn-1"), added("i9", message)];
    fake::feed(&mut app, "h1", "s2", update("s2", 3, events, Vec::new()));
    let shown = screen(&render(&mut app, 100, 14));
    assert_eq!(shown.matches("ship the echo").count(), 1, "{shown}");
    assert!(!shown.contains("sending"), "{shown}");
}

#[test]
fn a_refused_prompt_shows_not_sent_and_why() {
    let mut app = open_s2(vec![]);
    fake::type_text(&mut app, "ship the echo");
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Sent {
        origin: crate::compose::Origin::Prompt(fake::key("h1", "s2"), "ship the echo".into()),
        result: Err("the machine is not connected".into()),
    });
    insta::assert_snapshot!(render(&mut app, 100, 14).backend());
}

#[test]
fn the_palette_shows_why_a_command_failed() {
    let mut app = open_s2(vec![]);
    // The palette opens from the transcript; in the composer `:` is text.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char(':'));
    fake::type_text(&mut app, "mode yolo");
    press(&mut app, KeyCode::Enter);
    insta::assert_snapshot!(render(&mut app, 100, 12).backend());
}

#[test]
fn a_refused_command_shows_in_the_session_view() {
    let mut app = open_s2(vec![]);
    app.update(Msg::Sent {
        origin: crate::compose::Origin::Session(fake::key("h1", "s2")),
        result: Err("claude cannot switch models mid-session".into()),
    });
    insta::assert_snapshot!(render(&mut app, 100, 12).backend());
}

#[test]
fn the_new_session_dialog() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    machines[0].accounts = vec![fake::account("claude-main", "Main")];
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('n'));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Tab);
    insta::assert_snapshot!(render(&mut app, 100, 20).backend());
}

#[test]
fn the_session_list_badges_each_sessions_prs() {
    let mut app = fake::with_prs();
    // A sidebar of 30 columns or more has room for the badges.
    app.layout.sidebar = 34;
    let terminal = render(&mut app, 80, 10);
    insta::assert_snapshot!(terminal.backend());
    // The badge's number takes its PR state's colour, its marks the checks'.
    let buffer = terminal.backend().buffer();
    let row = |y: u16| (0..40).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    let s2 = (0..10).find(|&y| row(y).contains("#7")).unwrap();
    let at = row(s2).find("#7").unwrap();
    let x = u16::try_from(row(s2)[..at].chars().count()).unwrap();
    assert_eq!(buffer[(x, s2)].fg, Color::Green);
    assert_eq!(buffer[(x + 3, s2)].symbol(), "✓");
}

#[test]
fn p_shows_the_open_sessions_prs_tab() {
    let mut app = fake::with_prs();
    press(&mut app, KeyCode::Char('p'));
    press(&mut app, KeyCode::Char('j'));
    insta::assert_snapshot!(render(&mut app, 110, 24).backend());
    // Back in the chat, the tab row counts them.
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.focus, Focus::Transcript);
    let terminal = render(&mut app, 110, 24);
    let screen = terminal.backend().to_string();
    assert!(screen.contains("prs 2"), "{screen}");
    assert!(!screen.contains("x unlink"), "{screen}");
}

#[test]
fn a_session_without_prs_has_no_strip() {
    let mut app = fake::with_prs();
    press(&mut app, KeyCode::Char('G'));
    press(&mut app, KeyCode::Enter);
    let screen = render(&mut app, 110, 14).backend().to_string();
    assert!(!screen.contains("pull requests"), "{screen}");
}

#[test]
fn every_sessions_prs_are_listed_under_their_session() {
    let mut app = fake::with_prs();
    press(&mut app, KeyCode::Char('P'));
    press(&mut app, KeyCode::Char('G'));
    insta::assert_snapshot!(render(&mut app, 110, 14).backend());
}

#[test]
fn no_prs_anywhere_says_so() {
    let mut app = fake::tree();
    press(&mut app, KeyCode::Char('P'));
    let screen = render(&mut app, 110, 10).backend().to_string();
    assert!(screen.contains("No pull requests are linked"), "{screen}");
}

#[test]
fn the_link_prompt_names_its_session() {
    let mut app = fake::with_prs();
    press(&mut app, KeyCode::Char('L'));
    for c in "https://github.com/acme/app/pull/31".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    insta::assert_snapshot!(render(&mut app, 90, 12).backend());
}

#[test]
fn a_notice_replaces_the_connections_until_the_next_key() {
    let mut app = fake::tree();
    app.update(Msg::Notice(
        "pull request #4 does not exist in acme/app".into(),
    ));
    let screen = render(&mut app, 90, 8).backend().to_string();
    assert!(screen.contains("#4 does not exist"), "{screen}");
    press(&mut app, KeyCode::Char('j'));
    let screen = render(&mut app, 90, 8).backend().to_string();
    assert!(!screen.contains("#4 does not exist"), "{screen}");
    assert!(screen.contains("● box"), "{screen}");
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

pub(super) const LINK: &str = "herder://fleet?person=alice&passkey=Y3JlZC0x&host=192.168.1.5%3A7447&host=10.0.0.2%3A7447\
                    &fp=9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

#[test]
fn the_machines_panel_shows_connections_and_fingerprints() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let mut down = fake::machine("h2", "laptop", &[]);
    down.connection = ConnectionState::Disconnected {
        error: "connection refused".into(),
    };
    down.role = None;
    machines.push(down);
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('j'));
    insta::assert_snapshot!(render(&mut app, 90, 20).backend());
}

#[test]
fn an_owner_edits_a_machines_public_addresses_in_the_fleet() {
    let mut app = fake::tree();
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('p'));
    let panel = app.machine_panel.as_mut().unwrap();
    panel.edit = Some(crate::machines::PanelEdit::Public(Some(
        "203.0.113.7:7447 wss://box.example.com".into(),
    )));
    at_three_widths("public_addresses", &mut app);
}

#[test]
fn a_hubs_disk_and_each_hosts_usage_with_a_warning_when_nearly_full() {
    let text = |app: &mut App, width| format!("{:?}", render(app, width, 30).backend());
    let mut app = fake::hub_storage(212.4);
    let shown = text(&mut app, 100);
    assert!(shown.contains("212.4 / 480.0 GiB, 44%"), "{shown}");
    assert!(!shown.contains("nearly full"), "{shown}");
    let mut app = fake::hub_storage(412.8);
    at_three_widths("hub_storage", &mut app);
    let shown = text(&mut app, 100);
    assert!(shown.contains("3 hosts"), "{shown}");
    assert!(shown.contains("disk 86%"), "{shown}");
    assert!(
        shown.contains("412.8 / 480.0 GiB, 86% · nearly full"),
        "{shown}"
    );
    assert!(
        shown.contains("devbox    4 sessions · images 340 MiB of 1.0 GiB"),
        "{shown}"
    );
    assert!(
        shown.contains("laptop    1 session  · images off"),
        "{shown}"
    );
}

#[test]
fn the_fleet_ranks_a_machines_routes_on_this_device() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let mut hub = fake::machine("0193a5b2-7c1e", "home hub", &[]);
    hub.addresses = vec!["wss://hub.example.com".into()];
    let route = format!("hub://{}", hub.host_id);
    machines[0].addresses = vec![
        "192.168.1.5:7447".into(),
        "wg://home-udm/192.168.1.5:7447".into(),
        "100.101.1.2:7447".into(),
        route.clone(),
    ];
    machines[0].address = Some("100.101.1.2:7447".into());
    machines[0].pinned_address = Some("100.101.1.2:7447".into());
    machines[0].disabled_addresses = vec![route];
    machines.push(hub);
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('m'));
    // Its addresses say the choices; `o` lists them as routes.
    let shown = format!("{:?}", render(&mut app, 120, 30).backend());
    assert!(shown.contains("100.101.1.2:7447 (only"), "{shown}");
    assert!(shown.contains("through home hub (never)"), "{shown}");
    press(&mut app, KeyCode::Char('o'));
    press(&mut app, KeyCode::Char('j'));
    at_three_widths("routes", &mut app);
    let shown = format!("{:?}", render(&mut app, 120, 30).backend());
    for said in [
        "home network",
        "your VPN",
        "system VPN",
        "through home hub",
        "in use",
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }
}

#[test]
fn a_machine_reached_through_its_hub_names_the_hub() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let reached = machines[0].host_id.clone();
    let mut hub = fake::machine("0193a5b2-7c1e", "home hub", &[]);
    hub.addresses = vec!["wss://hub.example.com".into()];
    let route = format!("hub://{}", hub.host_id);
    machines[0].addresses = vec!["192.168.1.5:7447".into(), route.clone()];
    machines[0].address = Some(route);
    machines.push(hub);
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('m'));
    let shown = format!("{:?}", render(&mut app, 120, 30).backend());
    // On the machine's row, and in its addresses.
    assert!(shown.contains("through home hub"), "{shown}");
    assert!(
        shown.contains("192.168.1.5:7447, through home hub"),
        "{shown}"
    );
    assert!(!shown.contains("hub://"), "{shown}");

    // A route through a hub this device has left still reads as one.
    let mut machines = app.machines.clone();
    machines.retain(|m| m.name != "home hub");
    assert!(machines.iter().any(|m| m.host_id == reached));
    app.update(Msg::Machines(machines));
    let shown = format!("{:?}", render(&mut app, 120, 30).backend());
    assert!(shown.contains("through a hub"), "{shown}");
    assert!(!shown.contains("hub://"), "{shown}");
}

#[test]
fn the_machines_panel_shows_connection_quality() {
    let mut app = fake::tree();
    app.clock = Some(herder_protocol::Timestamp::from_second(320).unwrap());
    let mut machines = app.machines.clone();
    machines[0].quality = herder_client_core::ConnectionQuality {
        connected_since: Some(herder_protocol::Timestamp::from_second(200).unwrap()),
        reconnects: 1,
        last_rtt_ms: Some(12),
        average_rtt_ms: Some(14),
        min_rtt_ms: Some(9),
        max_rtt_ms: Some(31),
        missed_pongs: 2,
    };
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('m'));
    insta::assert_snapshot!(render(&mut app, 90, 20).backend());
}

#[test]
fn the_add_account_dialog_picks_a_provider_and_names_the_account() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    machines[0].accounts = vec![herder_protocol::Account {
        config_dir: None,
        account_id: herder_protocol::AccountId::new("claude-main"),
        provider: herder_protocol::Provider::Claude,
        label: "Main".into(),
        email: None,
        usage: Vec::new(),
        fallback: false,
        needs_login: None,
        endpoint: None,
        key_secret: None,
        hub_login: None,
        hub_proxy: false,
        provided_by_hub: None,
    }];
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('n'));
    press(&mut app, KeyCode::Right);
    // Past how the account runs, to the id.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    typed(&mut app, "codex-2");
    insta::assert_snapshot!(render(&mut app, 90, 20).backend());
}

#[test]
fn the_add_dialog_takes_a_link_or_its_fields() {
    let mut app = App::default();
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "box.lan");
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "9f86d0");
    press(&mut app, KeyCode::Enter);
    insta::assert_snapshot!(render(&mut app, 90, 20).backend());
}

#[test]
fn the_add_dialog_shows_the_fingerprint_to_check() {
    let mut app = fake::tree();
    app.update(Msg::Paste(LINK.into()));
    insta::assert_snapshot!(render(&mut app, 90, 16).backend());
    press(&mut app, KeyCode::Enter);
    let mut paired = fake::machine("h2", "laptop", &[]);
    paired.fingerprint = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".into();
    app.update(Msg::LoginCode("K7Q-4PD".into()));
    insta::assert_snapshot!("login_code", render(&mut app, 90, 20).backend());
    app.update(Msg::SignedIn(Ok(Box::new(paired))));
    insta::assert_snapshot!("paired", render(&mut app, 90, 16).backend());
}

#[test]
fn a_primary_counts_its_children_and_badges_the_ones_waiting_on_you() {
    let mut app = fake::escalated();
    let terminal = render(&mut app, 80, 10);
    // The primary's row counts the task that waits on the user.
    let buffer = terminal.backend().buffer();
    let sidebar = |y: u16| (0..25).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    let y = (0..10).find(|&y| sidebar(y).contains("app · api")).unwrap();
    assert!(
        sidebar(y).trim_end().ends_with('1'),
        "{}",
        terminal.backend()
    );
    // Folded, the row says how many it hides, and the count stays.
    press(&mut app, KeyCode::Char('z'));
    insta::assert_snapshot!(render(&mut app, 80, 10).backend());
    let screen = render(&mut app, 80, 10).backend().to_string();
    assert!(screen.contains("▸2 1"), "{screen}");
}

#[test]
fn the_inbox_shows_each_request_with_its_task_reason_and_note() {
    let mut app = fake::escalated();
    app.clock = Some(herder_protocol::Timestamp::from_second(320).unwrap());
    press(&mut app, KeyCode::Char('i'));
    insta::assert_snapshot!(render(&mut app, 110, 20).backend());
    press(&mut app, KeyCode::Enter);
    fake::type_text(&mut app, "9000");
    insta::assert_snapshot!("inbox_answer", render(&mut app, 110, 20).backend());
}

#[test]
fn an_empty_inbox_says_so() {
    let mut app = fake::tree();
    press(&mut app, KeyCode::Char('i'));
    let screen = render(&mut app, 100, 10).backend().to_string();
    assert!(screen.contains("Nothing is waiting on you."), "{screen}");
}

#[test]
fn a_child_names_its_primary_and_what_the_primary_answered() {
    let mut app = fake::escalated();
    let resolved = herder_protocol::EventBody::ApprovalResolved {
        approval_id: herder_protocol::ApprovalId::new("a7"),
        decision: herder_protocol::ApprovalOutcome::Allow,
        answered_by: herder_protocol::Answerer::Primary {
            session_id: herder_protocol::SessionId::new("s2"),
        },
    };
    fake::feed(
        &mut app,
        "h1",
        "s3",
        update("s3", 7, vec![resolved], Vec::new()),
    );
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Enter);
    insta::assert_snapshot!(render(&mut app, 110, 20).backend());
}

/// Snapshots `app` on a phone-sized screen and a desktop one, named `name_45x40` and
/// `name_120x40`.
fn narrow_and_wide(name: &str, app: &mut App) {
    for (width, height) in [(45, 40), (120, 40)] {
        let terminal = render(app, width, height);
        assert_last_column_blank(terminal.backend().buffer());
        insta::assert_snapshot!(format!("{name}_{width}x{height}"), terminal.backend());
    }
}

/// Snapshots `app` at the screenshots' sizes, a phone, a laptop terminal and a wide one,
/// named `name_45x40`, `name_100x30` and `name_160x40`.
fn at_three_widths(name: &str, app: &mut App) {
    for (width, height) in [(45, 40), (100, 30), (160, 40)] {
        let terminal = render(app, width, height);
        assert_last_column_blank(terminal.backend().buffer());
        insta::assert_snapshot!(format!("{name}_{width}x{height}"), terminal.backend());
    }
}

/// Nothing is written in the last column, where terminals disagree about wrapping.
fn assert_last_column_blank(buffer: &ratatui::buffer::Buffer) {
    let x = buffer.area.right() - 1;
    for y in buffer.area.top()..buffer.area.bottom() {
        assert_eq!(buffer[(x, y)], ratatui::buffer::Cell::default(), "row {y}");
    }
}

#[test]
fn up_to_64_columns_is_a_phone() {
    let mut app = fake::tree();
    // One pane: the list, full width, with a bar of buttons over the status line.
    for (width, phone) in [(64, true), (65, false)] {
        let screen = render(&mut app, width, 20).backend().to_string();
        assert_eq!(screen.contains("> open"), phone, "{width}:\n{screen}");
    }
}

#[test]
fn a_narrow_screen_shows_ascii_unless_glyphs_chose_unicode() {
    let mut app = fake::tree();
    let text = "Done — the “fix” works… mostly → ship it";
    let events = vec![added("i1", assistant(text))];
    fake::feed(&mut app, "h1", "s2", update("s2", 3, events, Vec::new()));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    let ascii = render(&mut app, 45, 20).backend().to_string();
    // Not even box drawing: it is two columns wide on some phones.
    assert!(ascii.is_ascii(), "{ascii}");
    assert!(
        ascii.contains(r#"Done - the "fix" works. mostly > ship"#),
        "{ascii}"
    );
    insta::assert_snapshot!(render(&mut app, 45, 20).backend());

    press(&mut app, KeyCode::Char(':'));
    fake::type_text(&mut app, "glyphs emoji");
    assert_eq!(app.update(key(KeyCode::Enter)), []);
    let palette = app.compose.palette.as_ref().unwrap();
    assert_eq!(
        palette.error.as_deref(),
        Some("usage: glyphs ascii|unicode")
    );
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char(':'));
    fake::type_text(&mut app, "glyphs unicode");
    assert_eq!(app.update(key(KeyCode::Enter)), [Effect::Save]);
    let unicode = render(&mut app, 45, 20).backend().to_string();
    assert!(
        unicode.contains("Done — the “fix” works… mostly → ship"),
        "{unicode}"
    );
}

#[test]
fn the_session_list_on_narrow_and_wide_screens() {
    let mut app = fake::with_prs();
    fake::feed(
        &mut app,
        "h1",
        "s3",
        update(
            "s3",
            5,
            vec![fake::approval("a1", "Bash: rm -rf target")],
            Vec::new(),
        ),
    );
    narrow_and_wide("list", &mut app);
}

#[test]
fn a_session_on_narrow_and_wide_screens() {
    let mut app = mid_turn();
    narrow_and_wide("session", &mut app);
}

#[test]
fn an_approval_on_a_narrow_screen_answers_without_esc() {
    let mut app = open_s2(vec![
        fake::started("turn-1"),
        fake::approval("a1", "Bash: rm -rf target"),
    ]);
    press(&mut app, KeyCode::Char('i'));
    insta::assert_snapshot!(render(&mut app, 45, 40).backend());
}

/// The P12.4 "Done when": every session's work state, attention first, without the archived
/// and moved ones.
#[test]
fn the_board_on_narrow_and_wide_screens() {
    let mut app = fake::board();
    press(&mut app, KeyCode::Char('B'));
    press(&mut app, KeyCode::Char('j'));
    at_three_widths("board", &mut app);
}

#[test]
fn the_inbox_on_narrow_and_wide_screens() {
    let mut app = fake::escalated();
    // Two minutes after the escalation.
    app.clock = Some(herder_protocol::Timestamp::from_second(320).unwrap());
    press(&mut app, KeyCode::Char('i'));
    at_three_widths("inbox", &mut app);
    // Answering: the answer is typed in a prompt under the list.
    press(&mut app, KeyCode::Enter);
    fake::type_text(&mut app, "9000");
    at_three_widths("inbox_answer", &mut app);
}

#[test]
fn every_pr_on_narrow_and_wide_screens() {
    let mut app = fake::with_prs();
    press(&mut app, KeyCode::Char('P'));
    at_three_widths("prs", &mut app);
}

#[test]
fn the_help_scrolls_on_a_small_screen() {
    let mut app = fake::tree();
    press(&mut app, KeyCode::Char('?'));
    let top = render(&mut app, 45, 30).backend().to_string();
    assert!(top.contains("j/k scroll"), "{top}");
    assert!(top.contains("everywhere"), "{top}");
    for _ in 0..1000 {
        press(&mut app, KeyCode::Char('j'));
    }
    let end = render(&mut app, 45, 30).backend().to_string();
    assert!(app.help);
    assert!(end.contains("this help"), "{end}");
    assert!(!end.contains("everywhere"), "{end}");
    // Other keys do nothing; esc closes it.
    press(&mut app, KeyCode::Char('x'));
    assert!(app.help);
    press(&mut app, KeyCode::Esc);
    assert!(!app.help);
}

#[test]
fn the_help_lists_every_section() {
    let mut app = fake::tree();
    press(&mut app, KeyCode::Char('?'));
    let terminal = render(&mut app, 100, 280);
    let screen = terminal.backend().to_string();
    for section in crate::keys::sections() {
        assert!(
            screen.contains(section.title),
            "no {:?}:\n{screen}",
            section.title
        );
    }
    // Everything fits: no scroll hint.
    assert!(!screen.contains("j/k scroll"), "{screen}");
    insta::assert_snapshot!(terminal.backend());
}

#[test]
fn the_bar_keeps_help_on_a_narrow_screen() {
    let mut app = mid_turn();
    for (width, focus) in [(72, Focus::Transcript), (72, Focus::Sessions)] {
        app.focus = focus;
        let terminal = render(&mut app, width, 24);
        let bar = terminal.backend().to_string();
        let bar = bar.lines().last().unwrap().to_owned();
        assert!(bar.contains("? help"), "{focus:?}: {bar}");
        insta::assert_snapshot!(format!("narrow_bar_{focus:?}"), bar);
    }
    // In the composer `?` types; the leader's opens the help.
    app.focus = Focus::Transcript;
    press(&mut app, KeyCode::Char('i'));
    assert_eq!(app.focus, Focus::Composer);
    let terminal = render(&mut app, 72, 24);
    let bar = terminal.backend().to_string();
    let bar = bar.lines().last().unwrap().to_owned();
    assert!(bar.contains("ctrl+x ? help"), "{bar}");
    insta::assert_snapshot!("narrow_bar_Composer", bar);
}

/// The screen `app` draws on a fresh `width` by `height` terminal.
fn fresh(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    render(app, width, height).backend().buffer().clone()
}

/// Resizes the test terminal as a terminal would and lets the app repaint, as the event loop
/// does.
fn resize(terminal: &mut Terminal<TestBackend>, app: &mut App, width: u16, height: u16) {
    terminal.backend_mut().resize(width, height);
    let effects = app.update(Msg::Resize);
    assert_eq!(effects, [crate::app::Effect::Repaint]);
    super::paint(
        terminal,
        app,
        super::Paint::Full,
        &mut ratatui::buffer::Buffer::default(),
    )
    .unwrap();
}

#[test]
fn resizing_narrow_wide_narrow_leaves_no_stale_cells() {
    let mut app = mid_turn();
    let mut terminal = Terminal::new(TestBackend::new(45, 40)).unwrap();
    super::paint(
        &mut terminal,
        &mut app,
        super::Paint::Diff,
        &mut ratatui::buffer::Buffer::default(),
    )
    .unwrap();
    for (width, height) in [(120, 40), (45, 40), (45, 22), (45, 40)] {
        resize(&mut terminal, &mut app, width, height);
        assert_eq!(
            *terminal.backend().buffer(),
            fresh(&mut app, width, height),
            "after resizing to {width}x{height}"
        );
    }
}

#[test]
fn a_resize_back_to_the_same_size_repaints_what_the_terminal_reflowed() {
    use ratatui::backend::Backend;
    use ratatui::buffer::Cell;

    let mut app = fake::tree();
    let mut terminal = Terminal::new(TestBackend::new(45, 40)).unwrap();
    let mut last = ratatui::buffer::Buffer::default();
    super::paint(&mut terminal, &mut app, super::Paint::Diff, &mut last).unwrap();
    // A phone keyboard opened and closed between two draws: the terminal reflowed its rows,
    // and its size is the one ratatui last drew at.
    let mut junk = Cell::default();
    junk.set_symbol("#");
    let cells: Vec<(u16, u16, Cell)> = (0..40)
        .flat_map(|y| (0..45).map(move |x| (x, y)))
        .map(|(x, y)| (x, y, junk.clone()))
        .collect();
    terminal
        .backend_mut()
        .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
        .unwrap();
    resize(&mut terminal, &mut app, 45, 40);
    assert_eq!(*terminal.backend().buffer(), fresh(&mut app, 45, 40));
}

/// [`fake::tree`] whose machine has three accounts, two with usage, and pins its sessions,
/// beside a disconnected machine with none; `s2` and `s3` run on `claude-main`.
fn with_accounts() -> App {
    let mut app = fake::tree();
    add_accounts(&mut app);
    app
}

/// Gives `app`'s first machine three accounts with usage, Claude's and Codex's, and adds a
/// disconnected `laptop`.
pub(super) fn add_accounts(app: &mut App) {
    use herder_protocol::{Provider, Timestamp, UsageWindow};

    let now = app.now().as_second();
    // Half a minute past each reset time, so the countdown reads the same while the test runs.
    let window = |name: &str, used_percent: f64, secs: i64| UsageWindow {
        window: name.into(),
        used_percent,
        resets_at: Some(Timestamp::from_second(now + secs + 30).unwrap()),
    };
    let mut machines = app.machines.clone();
    let mut main = fake::account("claude-main", "Main");
    main.usage = vec![
        window("five_hour", 42.0, 2 * 3600 + 13 * 60),
        window("seven_day", 74.0, 5 * 86400 + 3 * 3600),
        window("seven_day_fable", 93.0, 5 * 86400 + 3 * 3600),
    ];
    let mut codex = fake::account("codex", "codex");
    codex.provider = Provider::Codex;
    codex.usage = vec![
        window("five_hour", 8.0, 40 * 60),
        window("weekly", 20.0, 86400),
    ];
    let mut work = fake::account("claude-work", "Work");
    work.fallback = true;
    machines[0].accounts = vec![main, work, codex];
    machines[0].failover = herder_protocol::FailoverSettings { pin: true };
    let mut laptop = fake::machine("h2", "laptop", &[]);
    laptop.connection = ConnectionState::Disconnected {
        error: "connection refused".into(),
    };
    let mut cursor = fake::account("cursor", "Cursor");
    cursor.provider = Provider::Cursor;
    laptop.accounts = vec![cursor];
    machines.push(laptop);
    app.update(Msg::Machines(machines));
}

#[test]
fn the_accounts_screen_on_narrow_and_wide_screens() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('A'));
    at_three_widths("accounts", &mut app);
}

#[test]
fn the_add_account_dialog_over_the_accounts_screen() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('A'));
    press(&mut app, KeyCode::Char('n'));
    insta::assert_snapshot!(render(&mut app, 45, 40).backend());
}

#[test]
fn removing_an_account_asks_first_over_the_accounts_screen() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('A'));
    press(&mut app, KeyCode::Char('d'));
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn removing_an_account_names_its_email_and_only_its_machine() {
    let mut app = with_accounts();
    let mut machines = app.machines.clone();
    machines[0].accounts[0].email = Some("ana@acme.dev".into());
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('A'));
    press(&mut app, KeyCode::Char('d'));
    let screen = render(&mut app, 100, 30).backend().to_string();
    for text in [
        "Remove ana@acme.dev (Main) from box?",
        "Only from box. Other machines and the hub",
        "The sign-in stays on",
        "y remove from box  n keep",
    ] {
        assert!(screen.contains(text), "{text}\n{screen}");
    }
}

#[test]
fn deleting_a_secret_names_the_hub_and_asks_for_its_name() {
    let mut app = fake::secrets();
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('d'));
    typed(&mut app, "DB_");
    insta::assert_snapshot!("secrets_delete", render(&mut app, 100, 30).backend());
    let screen = render(&mut app, 100, 30).backend().to_string();
    for text in [
        "Delete the secret coingate-prod/DB_URL?",
        "From the hub hub, so from every host granted",
        "gone for good",
        "Type DB_URL to delete it.",
        "enter delete secret  esc keep",
    ] {
        assert!(screen.contains(text), "{text}\n{screen}");
    }
}

#[test]
fn forgetting_a_machine_says_it_is_only_on_this_device() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Char('d'));
    let screen = render(&mut app, 120, 30).backend().to_string();
    for text in [
        "Forget box on this device?",
        "Only on this device. box keeps running",
        "y forget on this device  n keep",
    ] {
        assert!(screen.contains(text), "{text}\n{screen}");
    }
}

#[test]
fn the_add_account_dialog_takes_an_endpoint_and_masks_its_key() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('A'));
    press(&mut app, KeyCode::Char('n'));
    // Claude can run against an endpoint: pick it, then fill the id, url and key.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Tab);
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    typed(&mut app, "claude-proxy");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "http://127.0.0.1:8317");
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "sk-proxy-1");
    let screen = render(&mut app, 90, 30).backend().to_string();
    assert!(!screen.contains("sk-proxy"), "{screen}");
    assert!(screen.contains(&"•".repeat(10)), "{screen}");
    assert!(!screen.contains("config dir"), "{screen}");
    insta::assert_snapshot!(render(&mut app, 90, 30).backend());
}

#[test]
fn the_add_account_dialog_offers_the_hubs_logins_with_nothing_to_type() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Char('A'));
    press(&mut app, KeyCode::Char('n'));
    let form = app
        .account_screen
        .as_mut()
        .unwrap()
        .adding
        .as_mut()
        .unwrap();
    form.hub = Some("https://cpa.lan:8317".into());
    // Login, endpoint, the hub's logins.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let screen = render(&mut app, 90, 30).backend().to_string();
    assert!(screen.contains("the hub's logins"), "{screen}");
    assert!(screen.contains("Nothing to type"), "{screen}");
    assert!(
        !screen.contains("url") && !screen.contains("key  "),
        "{screen}"
    );
    assert!(!screen.contains("config dir"), "{screen}");
    insta::assert_snapshot!(render(&mut app, 90, 30).backend());
}

#[test]
fn the_accounts_screen_says_an_account_s_key_comes_from_the_hub() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let mut hub = fake::endpoint_account("claude-hub", "Hub", "https://cpa.lan:8317");
    hub.key_secret = Some("CLIPROXYAPI_KEY".parse().unwrap());
    let proxy = fake::endpoint_account("claude-proxy", "Proxy", "http://127.0.0.1:8317");
    machines[0].accounts = vec![hub, proxy];
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('A'));
    let screen = render(&mut app, 90, 20).backend().to_string();
    assert!(
        screen.contains("endpoint  https://cpa.lan:8317"),
        "{screen}"
    );
    assert_eq!(screen.matches("key from the hub").count(), 1, "{screen}");
    insta::assert_snapshot!(render(&mut app, 90, 20).backend());
}

#[test]
fn the_accounts_screen_shows_an_endpoint_account_s_endpoint_instead_of_usage() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let mut proxy = fake::endpoint_account("claude-proxy", "Proxy", "http://127.0.0.1:8317");
    // Usage a login would report never shows for an endpoint account.
    proxy.usage = vec![herder_protocol::UsageWindow {
        window: "five_hour".into(),
        used_percent: 42.0,
        resets_at: None,
    }];
    machines[0].accounts = vec![proxy];
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('A'));
    let screen = render(&mut app, 90, 16).backend().to_string();
    assert!(
        screen.contains("endpoint  http://127.0.0.1:8317"),
        "{screen}"
    );
    assert!(!screen.contains("Session"), "{screen}");
    assert!(!screen.contains("l log in again"), "{screen}");
    insta::assert_snapshot!(render(&mut app, 90, 16).backend());
}

#[test]
fn the_accounts_screen_marks_hub_logins_and_shows_their_usage() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let mut work = fake::hub_login_account("work", "claude-ada@example.com.json", "Work");
    work.usage = vec![herder_protocol::UsageWindow {
        window: "five_hour".into(),
        used_percent: 42.0,
        resets_at: None,
    }];
    let mut spare = fake::hub_login_account("spare", "claude-old.json", "Spare");
    spare.fallback = true;
    machines[0].accounts = vec![work, spare];
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('A'));
    let screen = render(&mut app, 100, 20).backend().to_string();
    // A hub login's usage shows, unlike an endpoint account's, and no endpoint does.
    assert!(screen.contains("Session"), "{screen}");
    assert!(screen.contains("42%"), "{screen}");
    assert!(!screen.contains("endpoint"), "{screen}");
    // The hub's logins sit once, in their own group above the machines.
    assert_eq!(screen.matches("Hub · all machines").count(), 1, "{screen}");
    let hub = screen.find("Hub · all machines").unwrap();
    assert!(hub < screen.find("Work").unwrap(), "{screen}");
    assert_eq!(screen.matches("Work ").count(), 1, "{screen}");
    assert!(screen.contains("fallback"), "{screen}");
    // A quiet badge marks the fallback, and nothing says a login has reported no usage.
    assert_eq!(screen.matches(" fallback ").count(), 1, "{screen}");
    assert!(!screen.contains("no usage reported"), "{screen}");
    // Selected, the badge keeps a ground of its own on the highlight.
    press(&mut app, KeyCode::Char('j'));
    let terminal = render(&mut app, 100, 20);
    let buffer = terminal.backend().buffer();
    let (x, y) = (0..20)
        .flat_map(|y| (0..92).map(move |x| (x, y)))
        .find(|&(x, y)| {
            (0..8).all(|i| buffer[(x + i, y)].symbol() == &"fallback"[i as usize..=i as usize])
        })
        .unwrap_or_else(|| panic!("{screen}"));
    let theme = app.ui().theme.clone();
    assert_eq!(buffer[(x, y)].bg, theme.background, "{screen}");
    assert_eq!(buffer[(x - 3, y)].bg, theme.background_element, "{screen}");
    insta::assert_snapshot!(render(&mut app, 100, 20).backend());
}

#[test]
fn accounts_with_one_email_sit_under_their_own_machine() {
    let mut app = fake::tree();
    let mut machines = app.machines.clone();
    let login = |id: &str, email: &str| herder_protocol::Account {
        email: Some(email.to_owned()),
        ..fake::account(id, "Ada")
    };
    machines[0].accounts = vec![
        login("ada-box", "ada@example.com"),
        login("ops-box", "ops@example.com"),
    ];
    let mut laptop = fake::machine("h2", "laptop", &[]);
    laptop.accounts = vec![login("ada-laptop", "ada@example.com")];
    machines.push(laptop);
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('A'));
    let screen = render(&mut app, 100, 20).backend().to_string();
    let rows: Vec<&str> = screen.lines().collect();
    let at = |text: &str| {
        rows.iter()
            .position(|row| row.contains(text))
            .unwrap_or_else(|| panic!("{screen}"))
    };
    // Each under its machine's heading; the heading says where, so the row needs no tag.
    assert!(
        at("● box") < at("ada-box") && at("ada-box") < at("● laptop"),
        "{screen}"
    );
    assert!(at("● laptop") < at("ada-laptop"), "{screen}");
    let pane = rows[at("ada-box")].split('│').nth(1).unwrap_or_default();
    assert!(!pane.contains(" box "), "{screen}");
    assert!(screen.contains("3 accounts"), "{screen}");
}

#[test]
fn the_switch_dialog_marks_hub_logins_and_fallback_accounts() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Enter);
    app.open_switch();
    // The dialog lists the machine's accounts as they are now.
    let mut machines = app.machines.clone();
    let mut spare = fake::hub_login_account("spare", "claude-old.json", "Spare");
    spare.fallback = true;
    spare.usage = vec![herder_protocol::UsageWindow {
        window: "five_hour".into(),
        used_percent: 12.0,
        resets_at: None,
    }];
    machines[0].accounts.push(spare);
    app.update(Msg::Machines(machines));
    let screen = render(&mut app, 100, 30).backend().to_string();
    let line = screen
        .lines()
        .find(|line| line.contains("Spare"))
        .unwrap_or_default();
    assert!(
        line.contains("hub") && line.contains("fallback") && line.contains("12%"),
        "{screen}"
    );
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn the_switch_dialog_on_narrow_and_wide_screens() {
    let mut app = with_accounts();
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('s'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    narrow_and_wide("switch", &mut app);
}

#[test]
fn projects_across_machines_on_narrow_and_wide_screens() {
    let mut app = fake::projects();
    narrow_and_wide("projects", &mut app);
}

#[test]
fn chats_and_a_project_on_two_machines_in_the_sidebar_on_narrow_and_wide_screens() {
    let mut app = fake::sidebar();
    narrow_and_wide("sidebar_chats", &mut app);
}

#[test]
fn each_projects_prs_on_narrow_and_wide_screens() {
    let mut app = fake::projects();
    press(&mut app, KeyCode::Char('P'));
    at_three_widths("project_prs", &mut app);
}

#[test]
fn a_new_session_from_a_project_on_narrow_and_wide_screens() {
    let mut app = fake::projects();
    press(&mut app, KeyCode::Char('g'));
    press(&mut app, KeyCode::Char('n'));
    narrow_and_wide("project_new_session", &mut app);
}

#[test]
fn best_machine_in_the_new_session_dialog_on_narrow_and_wide_screens() {
    use herder_protocol::{
        CommandResult, FleetHost, PersonId, Placement, PlacementId, PlacementState, Provider,
        Timestamp, WaitReason,
    };
    let mut app = fake::projects();
    let mut machines = app.machines.clone();
    let mut hub = fake::machine("hub", "hub", &[]);
    hub.hosts = vec![FleetHost {
        addresses: Vec::new(),
        fingerprint: None,
        host_id: machines[0].host_id.clone(),
        host_name: machines[0].name.clone(),
        online: true,
        last_seen: Timestamp::UNIX_EPOCH,
        usage: None,
        relay: false,
    }];
    machines.push(hub);
    machines[0].accounts = vec![fake::account("claude-main", "Main")];
    app.update(Msg::Machines(machines));
    press(&mut app, KeyCode::Char('g'));
    press(&mut app, KeyCode::Char('n'));
    narrow_and_wide("best_machine_picker", &mut app);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let project = app
        .compose
        .dialog
        .as_ref()
        .and_then(|d| d.project.clone())
        .expect("a project");
    app.update(Msg::Sent {
        origin: crate::compose::Origin::Placement,
        result: Ok(CommandResult::Placement {
            placement: Placement {
                placement_id: PlacementId::new("pl1"),
                person_id: PersonId::new("p1"),
                project_id: project.clone(),
                provider: Provider::Claude,
                needs: Vec::new(),
                requested_at: Timestamp::UNIX_EPOCH,
                state: PlacementState::Waiting {
                    reason: WaitReason::NotCloned,
                    message: format!("no online machine has {project} cloned"),
                },
            },
        }),
    });
    narrow_and_wide("best_machine_waiting", &mut app);
}

#[test]
fn host_resources_in_the_machines_panel_on_narrow_and_wide_screens() {
    let mut app = fake::tree();
    fake::with_resources(&mut app, fake::host_resources(4), false);
    press(&mut app, KeyCode::Char('m'));
    at_three_widths("machine_resources", &mut app);
}

#[test]
fn a_hubs_status_shows_in_the_machines_panel() {
    use herder_protocol::{HostId, HostReplication, HubStatus};
    let mut app = fake::hub();
    let mut hub = app.machines[0].clone();
    hub.hub = Some(HubStatus {
        sessions: 3,
        events: 1250,
        storage_bytes: 3 << 20,
        hosts: vec![
            HostReplication {
                host_id: HostId::new("devbox"),
                sessions: 2,
                events: 1000,
                last_event_at: Some(herder_protocol::Timestamp::now()),
                lag_ms: Some(40),
            },
            HostReplication {
                host_id: HostId::new("laptop"),
                sessions: 1,
                events: 250,
                last_event_at: None,
                lag_ms: None,
            },
        ],
    });
    app.update(Msg::Machines(vec![hub]));
    press(&mut app, KeyCode::Char('m'));
    let screen = render(&mut app, 160, 40).backend().to_string();
    assert!(
        screen.contains("hub           3 sessions · 1250 events · 3 MiB"),
        "{screen}"
    );
    assert!(
        screen.contains("devbox        2 sessions · 1000 events · last event 0m ago · lag 40 ms"),
        "{screen}"
    );
    assert!(
        screen.contains("laptop        1 session · 250 events"),
        "{screen}"
    );
}

#[test]
fn a_sessions_usage_wait_and_leftovers_on_narrow_and_wide_screens() {
    let mut app = open_s2(vec![fake::status(
        herder_protocol::SessionStatus::WaitingForCapacity,
    )]);
    fake::with_resources(&mut app, fake::host_resources(4), true);
    at_three_widths("session_resources", &mut app);
}

#[test]
fn resource_figures_are_redrawn_as_they_arrive() {
    let mut app = open_s2(Vec::new());
    let text = |app: &mut App| format!("{:?}", render(app, 120, 40).backend());
    // Nothing to show yet: no strip.
    assert!(!text(&mut app).contains("resources"));
    fake::with_resources(&mut app, fake::host_resources(2), true);
    let shown = text(&mut app);
    assert!(
        shown.contains("cpu 12% · mem 768 MiB · 3 processes"),
        "{shown}"
    );
    assert!(shown.contains(":down brings app down"), "{shown}");
    assert!(!shown.contains("waiting for capacity"), "{shown}");
    let mut busier = fake::host_resources(2);
    busier.cpu_percent = 97.0;
    fake::with_resources(&mut app, busier, false);
    let shown = text(&mut app);
    assert!(shown.contains("cpu    97%"), "{shown}");
    assert!(!shown.contains("3 processes"), "{shown}");
}

#[test]
fn the_agent_session_view_on_narrow_and_wide_screens() {
    // docs/tui-design.md §2.1: messages, tool lines and blocks, the reply's footer, the
    // spinner and usage under the prompt.
    for (width, height) in [(45, 40), (100, 30), (160, 40)] {
        let mut app = fake::chat();
        insta::assert_snapshot!(
            format!("chat_{width}x{height}"),
            render(&mut app, width, height).backend()
        );
    }
}

#[test]
fn the_item_cursor_expands_tool_output_and_splits_diffs_when_wide() {
    let mut app = fake::chat();
    app.focus = Focus::Transcript;
    for id in ["r1", "c3"] {
        app.chat.expanded.insert(ItemId::new(id));
    }
    app.chat.cursor = Some(ItemId::new("c3"));
    app.chat.reveal = true;
    insta::assert_snapshot!(render(&mut app, 160, 50).backend());
}

#[test]
fn an_approval_replaces_the_prompt_and_a_question_sits_over_it() {
    let mut app = fake::chat_approval();
    insta::assert_snapshot!("chat_approval", render(&mut app, 100, 30).backend());
    let mut app = fake::chat_question();
    insta::assert_snapshot!("chat_question", render(&mut app, 45, 40).backend());
}

#[test]
fn a_secret_request_offers_store_and_masks_the_value() {
    let mut app = fake::chat_secret_request();
    insta::assert_snapshot!("secret_request", render(&mut app, 100, 30).backend());
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('y'),
        KeyModifiers::NONE,
    )));
    assert!(app.supply.is_some());
    fake::type_text(&mut app, "github_pat_SECRET");
    let screen = render(&mut app, 100, 30);
    assert!(!format!("{:?}", screen.backend()).contains("github_pat"));
    insta::assert_snapshot!("secret_request_value", screen.backend());
}

#[test]
fn the_command_popup_opens_over_the_transcript() {
    let mut app = fake::chat();
    fake::type_text(&mut app, "/mo");
    insta::assert_snapshot!(render(&mut app, 100, 30).backend());
}

#[test]
fn the_command_palette_on_narrow_and_wide_screens() {
    let mut app = open_s2(vec![fake::started("turn-1")]);
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('p'),
        KeyModifiers::CONTROL,
    )));
    assert!(app.compose.palette.is_some());
    narrow_and_wide("palette", &mut app);
    // Typing filters; names the search starts come first.
    fake::type_text(&mut app, "acc");
    insta::assert_snapshot!("palette_filtered", render(&mut app, 100, 20).backend());
}

#[test]
fn the_new_session_projects_on_narrow_and_wide_screens() {
    let mut app = fake::projects();
    press(&mut app, KeyCode::Char('v'));
    press(&mut app, KeyCode::Char('n'));
    narrow_and_wide("new_session_projects", &mut app);
}

#[test]
fn a_live_daemons_sessions_at_three_widths() {
    let mut app = fake::live();
    at_three_widths("live", &mut app);
    // The expanded tools, and the archived sessions shown.
    press(&mut app, KeyCode::Esc);
    for id in ["c3", "c4"] {
        app.chat.expanded.insert(herder_protocol::ItemId::new(id));
    }
    press(&mut app, KeyCode::Char('H'));
    at_three_widths("live_expanded", &mut app);
}

#[test]
fn sessions_are_named_by_their_first_prompt_and_archived_ones_hide() {
    let mut app = fake::live();
    let screen = render(&mut app, 160, 40).backend().to_string();
    // herder's own branches name nothing: the first prompt does, never the id.
    assert!(screen.contains("Fix the flaky reconnect"), "{screen}");
    let sidebar: String = screen
        .lines()
        .map(|line| line.chars().take(26).collect::<String>())
        .collect();
    assert!(!sidebar.contains("eq3z0kae"), "{screen}");
    // A branch someone named, without herder's prefix.
    assert!(sidebar.contains("p2d-6-secondary"), "{screen}");
    // Archived: counted, hidden until H.
    assert!(screen.contains("3 archived"), "{screen}");
    assert!(!screen.contains("Bump ratatui"), "{screen}");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('H'));
    let screen = render(&mut app, 160, 40).backend().to_string();
    assert!(screen.contains("Bump ratatui"), "{screen}");
}

#[test]
fn tool_calls_are_one_line_until_expanded_and_then_capped() {
    let mut app = fake::live();
    let screen = render(&mut app, 160, 40).backend().to_string();
    // One line, with how long it took; no output.
    let line = screen
        .lines()
        .find(|line| line.contains("cargo test -p herder-client-core reconnect"))
        .unwrap();
    assert!(line.contains("14s"), "{line}");
    assert!(!screen.contains("case_01"), "{screen}");
    assert!(!screen.contains("more lines"), "{screen}");
    app.chat.expanded.insert(herder_protocol::ItemId::new("c3"));
    let screen = render(&mut app, 160, 40).backend().to_string();
    assert!(screen.contains("case_10"), "{screen}");
    assert!(!screen.contains("case_11"), "{screen}");
    assert!(screen.contains("30 more lines"), "{screen}");
}

#[test]
fn a_failure_is_a_marker_and_muted_text_not_a_red_line() {
    let mut app = fake::live();
    let theme = crate::ui::theme::Theme::herder(crate::ui::theme::Mode::Dark);
    app.theme = theme.clone();
    let terminal = render(&mut app, 160, 40);
    let buffer = terminal.backend().buffer();
    for text in ["cargo clippy", "model opus-9"] {
        let (x, y) = find(buffer, text);
        assert_eq!(buffer[(x, y)].fg, theme.text_muted, "{text}");
        // The row's error colour is on its marker only.
        let red = (0..buffer.area.width)
            .filter(|&x| buffer[(x, y)].fg == theme.error && buffer[(x, y)].symbol() != " ")
            .count();
        assert!(red <= 2, "{text}: {red} red cells");
    }
}

#[test]
fn the_details_panel_wraps_rather_than_cuts_and_bars_take_one_row() {
    let mut app = fake::live();
    let screen = render(&mut app, 160, 40).backend().to_string();
    assert!(screen.contains("full_access"), "{screen}");
    assert!(screen.contains("~/Projects/herder-sh/herder"), "{screen}");
    // Thin bars: nothing that fills a cell to the next row.
    assert!(!screen.contains('█'), "{screen}");
    let bars: Vec<usize> = screen
        .lines()
        .filter(|line| line.contains("━") && line.contains('%'))
        .map(|line| line.chars().position(|c| c == '━').unwrap())
        .collect();
    assert!(
        bars.len() >= 2 && bars.windows(2).all(|w| w[0] == w[1]),
        "{bars:?}"
    );
    // Load as labels and values.
    assert!(screen.contains("cpu    44%"), "{screen}");
    assert!(screen.contains("mem    45%"), "{screen}");
}

/// Where `text` starts in `buffer`.
fn find(buffer: &ratatui::buffer::Buffer, text: &str) -> (u16, u16) {
    let wanted: Vec<String> = text.chars().map(String::from).collect();
    for y in 0..buffer.area.height {
        let row: Vec<&str> = (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect();
        for x in 0..row.len().saturating_sub(wanted.len()) {
            if row[x..x + wanted.len()]
                .iter()
                .zip(&wanted)
                .all(|(a, b)| a == b)
            {
                return (u16::try_from(x).unwrap(), y);
            }
        }
    }
    panic!("no {text:?}");
}

/// [`TestBackend`] that counts its clears.
struct Clears(TestBackend, usize);

impl ratatui::backend::Backend for Clears {
    type Error = <TestBackend as ratatui::backend::Backend>::Error;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        self.0.draw(content)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<ratatui::layout::Position, Self::Error> {
        self.0.get_cursor_position()
    }
    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        position: P,
    ) -> Result<(), Self::Error> {
        self.0.set_cursor_position(position)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.1 += 1;
        self.0.clear()
    }
    fn clear_region(&mut self, kind: ratatui::backend::ClearType) -> Result<(), Self::Error> {
        self.1 += 1;
        self.0.clear_region(kind)
    }
    fn size(&self) -> Result<ratatui::layout::Size, Self::Error> {
        self.0.size()
    }
    fn window_size(&mut self) -> Result<ratatui::backend::WindowSize, Self::Error> {
        self.0.window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.flush()
    }
}

#[test]
fn a_resync_writes_every_cell_again_without_a_clear() {
    use ratatui::backend::Backend;
    use ratatui::buffer::Cell;

    let mut app = fake::tree();
    let mut terminal = Terminal::new(Clears(TestBackend::new(45, 40), 0)).unwrap();
    let mut last = ratatui::buffer::Buffer::default();
    assert!(super::paint(&mut terminal, &mut app, super::Paint::Diff, &mut last).unwrap());
    // The terminal lost track of the screen, as a phone app over mosh may.
    let mut junk = Cell::default();
    junk.set_symbol("#");
    let cells: Vec<(u16, u16, Cell)> = (0..40)
        .flat_map(|y| (0..45).map(move |x| (x, y)))
        .map(|(x, y)| (x, y, junk.clone()))
        .collect();
    terminal
        .backend_mut()
        .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
        .unwrap();
    super::paint(&mut terminal, &mut app, super::Paint::Resync, &mut last).unwrap();
    assert_eq!(terminal.backend().1, 0, "a resync never clears");
    assert_eq!(*terminal.backend().0.buffer(), fresh(&mut app, 45, 40));
}

#[test]
fn an_unchanged_frame_writes_nothing() {
    let mut app = fake::tree();
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut last = ratatui::buffer::Buffer::default();
    assert!(super::paint(&mut terminal, &mut app, super::Paint::Full, &mut last).unwrap());
    // Nothing changed: the terminal gets nothing, however often the loop asks.
    for _ in 0..3 {
        assert!(!super::paint(&mut terminal, &mut app, super::Paint::Diff, &mut last).unwrap());
    }
    // A change is written, and only the frame after it.
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('j'),
        KeyModifiers::NONE,
    )));
    assert!(super::paint(&mut terminal, &mut app, super::Paint::Diff, &mut last).unwrap());
    assert_eq!(*terminal.backend().buffer(), fresh(&mut app, 100, 30));
    assert!(!super::paint(&mut terminal, &mut app, super::Paint::Diff, &mut last).unwrap());
}

pub(super) fn limit_reset() -> App {
    let mut app = fake::chat();
    let key = app.open.clone().unwrap();
    let turn_id = app.open_session().unwrap().turn.clone().unwrap();
    let at = "2026-10-03T21:20:00Z".parse().unwrap();
    let mut machines = app.machines.clone();
    machines[0].accounts[0].usage[0].used_percent = 100.0;
    machines[0].accounts[0].usage[0].resets_at = Some(at);
    app.update(Msg::Machines(machines));
    fake::feed(
        &mut app,
        key.host_id.as_str(),
        key.session_id.as_str(),
        fake::update(
            key.session_id.as_str(),
            100,
            vec![
                herder_protocol::EventBody::TurnFailed {
                    turn_id,
                    error: herder_protocol::TurnError {
                        class: herder_protocol::ErrorClass::LimitReached,
                        message: "5-hour limit reached".into(),
                    },
                },
                herder_protocol::EventBody::SessionStatusChanged {
                    status: herder_protocol::SessionStatus::WaitingForCapacity,
                    retry_at: Some(at),
                },
            ],
            Vec::new(),
        ),
    );
    app
}

#[test]
fn usage_reset_wait_shows_its_deadline() {
    let app = limit_reset();
    let lines = super::resources::lines(&app, true);
    let shown = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        shown.contains("waiting for limit reset") && shown.contains("21:20 UTC"),
        "{shown}"
    );
    assert!(!shown.contains("waiting for capacity"), "{shown}");
}

#[test]
fn a_fork_reads_as_a_switch_to_its_machine() {
    let app = open_s2(vec![herder_protocol::EventBody::SessionForked {
        from_session: herder_protocol::SessionId::new("s0"),
        from_host: herder_protocol::HostId::new("laptop-id"),
    }]);
    let session = &app.sessions[&fake::key("h1", "s2")];
    let (rows, _) = super::transcript::rows(&app, session, 80);
    let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
    assert!(
        text.iter()
            .any(|line| line.contains(" switched to box (from laptop-id) ")),
        "{text:?}"
    );
}

#[test]
fn a_follow_up_shows_as_from_herder() {
    let mut follow_up = item(
        "i2",
        ItemBody::UserMessage {
            text: "CI failed on #7: test. Find out why, fix it and push.".into(),
            attachments: Vec::new(),
        },
    );
    follow_up.follow_up = Some(herder_protocol::FollowUp {
        reason: herder_protocol::FollowUpReason::CiFailed,
        pr: Some(7),
        head_sha: Some("abc123".into()),
    });
    let app = open_s2(vec![
        fake::started("turn-1"),
        added(
            "i1",
            ItemBody::UserMessage {
                text: "Fix the build.".into(),
                attachments: Vec::new(),
            },
        ),
        herder_protocol::EventBody::ItemAdded { item: follow_up },
    ]);
    let session = &app.sessions[&fake::key("h1", "s2")];
    let (rows, _) = super::transcript::rows(&app, session, 80);
    let text: Vec<String> = rows.iter().map(|row| row.line.to_string()).collect();
    let line = |prompt: &str| text.iter().find(|line| line.contains(prompt)).unwrap();
    assert!(line("CI failed on #7").contains(" herder "), "{text:?}");
    assert!(!line("Fix the build.").contains(" herder "), "{text:?}");
}

#[test]
fn the_secrets_screen_at_three_widths() {
    let mut app = fake::secrets();
    press(&mut app, KeyCode::Char('j'));
    at_three_widths("secrets", &mut app);
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(
        screen.contains("j/k move  n new set  e replace  a add secret  s hosts  ? help"),
        "{screen}"
    );
    press(&mut app, KeyCode::Char('s'));
    at_three_widths("secrets_hosts", &mut app);
}

#[test]
fn the_secret_value_is_masked_as_it_is_typed_and_never_drawn() {
    let mut app = fake::secrets();
    press(&mut app, KeyCode::Char('a'));
    for c in "NPM_TOKEN\tpublishes packages\tnpm_s3cr3t".chars() {
        press(
            &mut app,
            if c == '\t' {
                KeyCode::Tab
            } else {
                KeyCode::Char(c)
            },
        );
    }
    for (width, height) in [(45, 40), (100, 30), (160, 40)] {
        let screen = render(&mut app, width, height).backend().to_string();
        assert!(!screen.contains("npm_s3cr3t"), "{screen}");
        assert!(!screen.contains("s3cr3t"), "{screen}");
    }
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(screen.contains(&"•".repeat(10)), "{screen}");
    insta::assert_snapshot!("secrets_put", render(&mut app, 100, 30).backend());
    // Sent: nothing of it is left to draw, and a refusal asks for it again.
    let effects = app.update(key(KeyCode::Enter));
    let [Effect::Send { origin, .. }] = effects.as_slice() else {
        panic!("one command");
    };
    app.update(Msg::Sent {
        origin: origin.clone(),
        result: Err("the hub is unreachable".into()),
    });
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(!screen.contains('•'), "{screen}");
    assert!(screen.contains("the hub is unreachable"), "{screen}");
}

#[test]
fn a_hub_that_refuses_secrets_says_why_on_the_screen() {
    let mut app = fake::secrets();
    let effects = app.update(key(KeyCode::Char('r')));
    for effect in effects {
        let Effect::Send { origin, .. } = effect else {
            continue;
        };
        app.update(Msg::Sent {
            origin,
            result: Err("this hub has no secrets key configured".into()),
        });
    }
    let screen = render(&mut app, 100, 20).backend().to_string();
    assert!(screen.contains("hub has no secrets to show"), "{screen}");
    assert!(
        screen.contains("this hub has no secrets key configured"),
        "{screen}"
    );
}

#[test]
fn the_fleet_offers_secrets_on_a_hub_and_backup_elsewhere() {
    let mut app = fake::backups();
    let screen = render(&mut app, 120, 20).backend().to_string();
    assert!(
        screen.contains("b backup") && !screen.contains("s secrets"),
        "{screen}"
    );
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    let screen = render(&mut app, 120, 20).backend().to_string();
    assert!(
        screen.contains("s secrets") && !screen.contains("b backup"),
        "{screen}"
    );
}

/// `s2` of [`fake::tree`] open on `turns` turns of a prompt, a thought, a command and its
/// output, and a Markdown answer: a long transcript.
fn long_transcript(turns: usize) -> App {
    let mut app = fake::tree();
    let mut events = Vec::new();
    for turn in 0..turns {
        let id = |n: usize| format!("t{turn}-{n}");
        events.extend([
            added(
                &id(0),
                ItemBody::UserMessage {
                    text: format!("Step {turn}: add a health endpoint and test it, then document it."),
                    attachments: Vec::new(),
                },
            ),
            added(
                &id(1),
                ItemBody::Reasoning {
                    text: "The router lives in src/api.rs.".into(),
                },
            ),
            added(
                &id(2),
                ItemBody::ToolCall {
                    name: "Bash".into(),
                    input: json!({"command": "cargo test --workspace"}),
                },
            ),
            added(
                &id(3),
                ItemBody::ToolResult {
                    call_id: ItemId::new(id(2)),
                    output: "running 12 tests\ntest a ... ok\n\ntest result: ok".into(),
                    is_error: false,
                },
            ),
            added(
                &id(4),
                assistant(
                    "## Plan\nI added `GET /health`; it returns 200 with the build version, \
                     so load balancers can probe it. The route sits next to the others in \
                     **src/api.rs**, and the test checks the body as well as the status.\n\
                     - one route\n- one test\n- one line in the docs\n\
                     ```rust\nfn health() -> &'static str {\n    env!(\"CARGO_PKG_VERSION\")\n}\n```",
                ),
            ),
        ]);
    }
    let count = events.len();
    fake::feed(&mut app, "h1", "s2", update("s2", 3, events, Vec::new()));
    assert!(count >= turns * 5);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    app
}

/// The rows of `terminal`'s screen from `from` down, as text.
fn screen_rows(terminal: &Terminal<TestBackend>, from: u16) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    (from..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn the_composer_keeps_the_mode_whole_on_its_status_row() {
    for (width, height) in [(60, 30), (100, 30), (160, 40)] {
        let mut app = fake::chat();
        let session = app.sessions.get_mut(&fake::key("h1", "s2")).unwrap();
        session.model = "claude-opus-5-5".to_owned();
        session.permission_mode = herder_protocol::PermissionMode::FullAccess;
        let terminal = render(&mut app, width, height);
        // The prompt box, the status row, the rule and the bar.
        let rows = screen_rows(&terminal, height - 7);
        insta::assert_snapshot!(format!("composer_{width}"), rows.join("\n"));
        // The placeholder, a blank text row, the bottom border, then one status row with the
        // turn, the meta and the usage, the usage last.
        let prompt = rows
            .iter()
            .position(|row| row.contains("Write a prompt"))
            .unwrap();
        let status = &rows[prompt + 3];
        assert!(status.contains("working"), "{rows:#?}");
        assert!(status.contains("full access"), "{rows:#?}");
        if width >= super::NARROW {
            assert!(
                status.contains("full access  claude-main 5h 38%"),
                "{rows:#?}"
            );
            // The bar starts with its mode badge: hints that do not fit are left out whole.
            assert!(rows[6].trim_start().starts_with("PROMPT"), "{rows:#?}");
        }
    }
}

#[test]
fn only_full_access_stands_out_on_the_status_row() {
    use herder_protocol::PermissionMode;
    for (mode, word, bold) in [
        (PermissionMode::Ask, "ask", false),
        (PermissionMode::FullAccess, "full access", true),
    ] {
        let mut app = fake::chat();
        let session = app.sessions.get_mut(&fake::key("h1", "s2")).unwrap();
        session.permission_mode = mode;
        let terminal = render(&mut app, 100, 30);
        let buffer = terminal.backend().buffer();
        let rows = screen_rows(&terminal, 0);
        let y = rows
            .iter()
            .position(|row| row.contains("working") && row.contains(word))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        let x = rows[y][..rows[y].find(word).unwrap()].chars().count();
        let cell = &buffer[(u16::try_from(x).unwrap(), u16::try_from(y).unwrap())];
        assert_eq!(cell.modifier.contains(Modifier::BOLD), bold, "{rows:#?}");
        let muted = app.ui().theme.text_muted;
        assert_eq!(cell.fg == muted, !bold, "{rows:#?}");
    }
}

#[test]
fn a_long_model_gives_way_to_the_permission_mode() {
    let mut app = fake::chat();
    let session = app.sessions.get_mut(&fake::key("h1", "s2")).unwrap();
    session.model = "claude-opus-5-5-20261019-extended-preview".to_owned();
    session.permission_mode = herder_protocol::PermissionMode::FullAccess;
    let terminal = render(&mut app, 45, 30);
    let rows = screen_rows(&terminal, 0);
    let prompt = rows
        .iter()
        .position(|row| row.contains("Write a prompt"))
        .unwrap();
    // On the status row the model gives way, and the mode and the usage stay whole.
    let status = &rows[prompt + 3];
    assert!(status.contains("full access  5h 38%"), "{rows:#?}");
    // No stub of a model name: whole or not at all.
    assert!(!status.contains("claude"), "{rows:#?}");
}

/// Where the open transcript's rows are kept: the same while nothing rebuilds them.
fn rows_at(app: &App) -> *const super::transcript::Row {
    app.transcript.rows.as_ptr()
}

#[test]
fn scrolling_a_long_transcript_draws_from_its_rows_as_built() {
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};
    let mut app = long_transcript(50);
    let mut terminal = Terminal::new(TestBackend::new(160, 40)).unwrap();
    let mut draw = |app: &mut App| {
        terminal.draw(|frame| super::draw(frame, app)).unwrap();
        terminal.backend().to_string()
    };
    let end = draw(&mut app);
    let built = rows_at(&app);
    // Keys, the wheel and the item cursor scroll over the rows already built.
    press(&mut app, KeyCode::Char('k'));
    press(&mut app, KeyCode::PageUp);
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 80,
        row: 10,
        modifiers: KeyModifiers::NONE,
    };
    app.update(Msg::Mouse(wheel));
    press(&mut app, KeyCode::Char('['));
    let scrolled = draw(&mut app);
    assert_ne!(scrolled, end);
    assert_eq!(rows_at(&app), built);
    // So does writing in the prompt.
    press(&mut app, KeyCode::Char('i'));
    fake::type_text(&mut app, "hello");
    draw(&mut app);
    assert_eq!(rows_at(&app), built);
    press(&mut app, KeyCode::Esc);
    // An item expanded or a new one coming in builds them again, and shows it.
    press(&mut app, KeyCode::Char('e'));
    draw(&mut app);
    assert_ne!(rows_at(&app), built);
    let built = rows_at(&app);
    press(&mut app, KeyCode::Char('G'));
    let streaming = vec![item("new", assistant("The very last words"))];
    fake::feed(
        &mut app,
        "h1",
        "s2",
        update("s2", 1000, Vec::new(), streaming),
    );
    let fed = draw(&mut app);
    assert_ne!(rows_at(&app), built);
    assert!(fed.contains("The very last words"), "{fed}");
}

/// A scroll step on a long transcript (300 turns, 1,500 items) on a wide screen costs a
/// fraction of laying the transcript out: before the rows were kept, every step laid out
/// every item again, Markdown and all.
#[test]
fn scrolling_a_long_transcript_keeps_up_with_key_repeat() {
    let mut app = long_transcript(300);
    let mut terminal = Terminal::new(TestBackend::new(200, 60)).unwrap();
    terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    let steps = 50;
    let start = std::time::Instant::now();
    for _ in 0..steps {
        press(&mut app, KeyCode::Char('k'));
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    }
    let step = start.elapsed() / steps;
    let rebuilds = 5;
    let start = std::time::Instant::now();
    for _ in 0..rebuilds {
        app.revision += 1;
        terminal.draw(|frame| super::draw(frame, &mut app)).unwrap();
    }
    let rebuild = start.elapsed() / rebuilds;
    eprintln!("a scroll step: {step:?}; a frame laying the transcript out: {rebuild:?}");
    assert!(step * 4 < rebuild, "{step:?} a step, {rebuild:?} a rebuild");
}

/// The table a user saw drawn as raw text (P2d.13).
const PRINTERS: &str = "Here is how they compare:\n\n\
    | | P2S | X2D |\n\
    |---|---|---|\n\
    | Price (US, Bambu store) | $549 / $749 with AMS 2 Pro | $649 / $899 with AMS 2 Pro |\n\
    | Nozzles | 1 | **2** |\n\
    | Build volume | 256×256×256 mm | 256×256×260 mm with one nozzle, 235.5×256×256 mm with both |\n\
    \nBoth print PLA at 220°C.";

/// `s2` open with `text` as the agent's answer, streaming still if `streaming`.
fn answered(text: &str, streaming: bool) -> App {
    let mut app = open_s2(Vec::new());
    let (done, live) = if streaming {
        (Vec::new(), vec![item("t1", assistant(text))])
    } else {
        (vec![added("t1", assistant(text))], Vec::new())
    };
    fake::feed(&mut app, "h1", "s2", update("s2", 10, done, live));
    press(&mut app, KeyCode::Esc);
    app
}

#[test]
fn a_table_draws_in_boxes_at_its_natural_width_or_wrapped() {
    for width in [220, 120] {
        let mut app = answered(PRINTERS, false);
        insta::assert_snapshot!(
            format!("table_{width}"),
            render(&mut app, width, 26).backend()
        );
    }
}

#[test]
fn a_table_aligns_its_columns_and_keeps_inline_styles() {
    let text = "| Left | Centre | Right |\n|:--|:-:|--:|\n| `code` | *emph* | [link](http://x) |\n\
                | 漢字 | 🐑 | 1.5 |";
    let mut app = answered(text, false);
    let terminal = render(&mut app, 100, 14);
    insta::assert_snapshot!(terminal.backend());
    let buffer = terminal.backend().buffer();
    let theme = &app.theme;
    // The first `symbol` right of the sidebar.
    let at = |symbol: &str| {
        (0..buffer.area.height)
            .flat_map(|y| (26..buffer.area.width).map(move |x| (x, y)))
            .find(|&(x, y)| buffer[(x, y)].symbol() == symbol)
            .map(|pos| &buffer[pos])
            .unwrap()
    };
    assert_eq!(at("┌").fg, theme.border);
    assert!(at("L").modifier.contains(ratatui::style::Modifier::BOLD));
    assert_eq!(at("c").fg, theme.markdown_code);
}

#[test]
fn a_table_on_a_phone_wraps_its_cells_within_their_columns() {
    let mut app = answered(PRINTERS, false);
    app.glyphs = Some(crate::ui::glyphs::Glyphs::Unicode);
    insta::assert_snapshot!(render(&mut app, 45, 30).backend());
}

#[test]
fn a_table_too_wide_to_wrap_shows_each_row_as_a_block() {
    let text = "| Model | Nozzles | Volume | Speed | Price | Enclosed |\n\
                |---|--:|---|--:|--:|---|\n\
                | P2S | 1 | 256×256×256 mm | 600 mm/s | $549 | yes |\n\
                | X2D | **2** | 256×256×260 mm | 600 mm/s | $649 | yes |";
    let mut app = answered(text, false);
    app.glyphs = Some(crate::ui::glyphs::Glyphs::Unicode);
    insta::assert_snapshot!(render(&mut app, 45, 30).backend());
}

#[test]
fn a_streaming_table_draws_its_rows_so_far() {
    // The delimiter row still coming in.
    let mut app = answered("| | P2S | X2D |\n|---|--", true);
    insta::assert_snapshot!(
        "table_streaming_delimiter",
        render(&mut app, 100, 12).backend()
    );
    // A row cut off mid-cell.
    let mut app = answered("| | P2S | X2D |\n|---|---|---|\n| Nozzles | 1 | **2", true);
    insta::assert_snapshot!("table_streaming_row", render(&mut app, 100, 12).backend());
}

/// The prompt at the bottom of a session is a box, unfocused and focused, idle and mid-turn,
/// at 60, 100 and 160 columns: a blank row over it, a rounded border in the accent with
/// focus, the cursor and the placeholder apart, `provider · model · mode` in the bottom
/// border, and the status row under the box.
#[test]
fn the_prompt_box_reads_as_an_input() {
    use herder_protocol::{EventBody, TurnId};
    for running in [false, true] {
        for focused in [false, true] {
            for width in [60, 100, 160] {
                let mut app = fake::chat();
                if !running {
                    let done = EventBody::TurnCompleted {
                        turn_id: TurnId::new("turn-2"),
                        usage: None,
                    };
                    fake::feed(
                        &mut app,
                        "h1",
                        "s2",
                        update("s2", 300, vec![done], Vec::new()),
                    );
                }
                if !focused {
                    app.focus = Focus::Transcript;
                }
                let theme = app.ui().theme.clone();
                let terminal = render(&mut app, width, 24);
                let buffer = terminal.backend().buffer();
                assert_last_column_blank(buffer);
                let name = format!(
                    "prompt_box_{}_{}_{width}",
                    if running { "running" } else { "idle" },
                    if focused { "focused" } else { "unfocused" },
                );
                insta::assert_snapshot!(name, terminal.backend());
                let rows = screen_rows(&terminal, 0);
                let screen = rows.join("\n");
                let text = rows
                    .iter()
                    .position(|row| row.contains("Write a prompt"))
                    .unwrap_or_else(|| panic!("{screen}"));
                let at = rows[text].find("Write a prompt").unwrap();
                let x = u16::try_from(rows[text][..at].chars().count()).unwrap();
                let y = u16::try_from(text).unwrap();
                // The cursor, a space, then the placeholder; unfocused, no cursor.
                let left = if focused { x - 4 } else { x - 2 };
                if focused {
                    let cursor = &buffer[(x - 2, y)];
                    assert!(cursor.modifier.contains(Modifier::REVERSED), "{screen}");
                    assert_eq!(buffer[(x - 1, y)].symbol(), " ", "{screen}");
                }
                // A border down the left, a column of padding inside it.
                assert!(matches!(buffer[(left, y)].symbol(), "│" | "|"), "{screen}");
                assert_eq!(buffer[(left + 1, y)].symbol(), " ", "{screen}");
                let border = if focused { theme.primary } else { theme.border };
                assert_eq!(buffer[(left, y)].fg, border, "{screen}");
                // A rounded top over the text, a blank row over that.
                assert!(
                    matches!(buffer[(left, y - 1)].symbol(), "╭" | "+"),
                    "{screen}"
                );
                let blank = (left..left + 20).all(|x| buffer[(x, y - 2)].symbol() == " ");
                assert!(blank, "{screen}");
                // Two text rows at least, then a plain bottom border.
                let bottom = &rows[text + 2];
                assert!(bottom.contains('╰') || bottom.contains('+'), "{screen}");
                assert!(!bottom.contains("claude-opus"), "{screen}");
                // One status row under the box: the turn, then the meta and the usage.
                let status = &rows[text + 3];
                assert_eq!(status.contains("working"), running, "{screen}");
                assert!(status.contains("claude-opus"), "{screen}");
                assert!(status.contains("38%"), "{screen}");
            }
        }
    }
}

#[test]
fn the_details_panel_wraps_long_lines_at_words() {
    // A long machine name and account label, as on a real fleet, in the 40-column panel.
    let mut app = fake::chat();
    let mut machines = app.machines.clone();
    machines[0].name = "fable-workstation-eu-central".to_owned();
    machines[0].accounts[0].label = "Fable team weekly plan (eu-central)".to_owned();
    app.update(Msg::Machines(machines));
    fake::with_resources(&mut app, fake::host_resources(4), true);
    for width in [160, 190] {
        let terminal = render(&mut app, width, 40);
        assert_last_column_blank(terminal.backend().buffer());
        insta::assert_snapshot!(format!("details_long_{width}"), terminal.backend());
        // The panel: right of the last separator, past its inset.
        let rows = screen_rows(&terminal, 0);
        let panel: Vec<String> = rows
            .iter()
            .map(|row| {
                let at = row.rfind('│').map_or(0, |at| at + '│'.len_utf8());
                row[at..].trim().to_owned()
            })
            .collect();
        let text = panel.join("\n");
        // Wrapped whole: each word is on one row, the rest of a line indented under it.
        assert!(
            text.contains("Resources ·\nfable-workstation-eu-central\n"),
            "{text}"
        );
        assert!(
            text.contains("Usage · Fable team weekly plan\n(eu-central)\n"),
            "{text}"
        );
        assert!(!text.contains('…'), "{text}");
    }
}

/// A session opened before its journal replayed as far as its machine lists asks once for its
/// latest events and shows them, under a line that says the earlier ones load, until the
/// replay reaches them; then the whole transcript shows, each message once.
#[test]
fn a_session_opened_mid_replay_shows_its_latest_events_until_the_replay_reaches_them() {
    use crate::app::Latest;
    use crate::compose::Origin;
    use herder_protocol::{CommandBody, CommandResult, EventBody, SessionStatus};

    let mut app = fake::tree();
    let s2 = fake::key("h1", "s2");
    for machine in &mut app.machines {
        for head in &mut machine.sessions {
            if head.session_id == s2.session_id {
                head.head_seq = 40;
            }
        }
    }
    let asked = Effect::Send {
        host_id: s2.host_id.clone(),
        command: CommandBody::GetLatestEvents {
            session_id: s2.session_id.clone(),
        },
        origin: Origin::Latest(s2.clone()),
    };
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(app.open.as_ref(), Some(&s2));
    assert!(effects.contains(&asked), "{effects:?}");
    let again = app.update(Msg::Tick(std::time::Instant::now()));
    assert!(!again.contains(&asked), "asked twice");

    let latest = vec![
        added("i39", assistant("The latest answer.")),
        fake::status(SessionStatus::Idle),
    ];
    app.update(Msg::Sent {
        origin: Origin::Latest(s2.clone()),
        result: Ok(CommandResult::LatestEvents {
            events: update("s2", 39, latest, Vec::new()).events,
        }),
    });
    let shown = screen(&render(&mut app, 100, 20));
    assert!(shown.contains("loading earlier messages…"), "{shown}");
    assert!(shown.contains("The latest answer."), "{shown}");

    let replay: Vec<EventBody> = (3..=38)
        .map(|n| added(&format!("i{n}"), assistant(&format!("Answer {n}."))))
        .chain([
            added("i39", assistant("The latest answer.")),
            fake::status(SessionStatus::Idle),
        ])
        .collect();
    fake::feed(&mut app, "h1", "s2", update("s2", 3, replay, Vec::new()));
    assert!(matches!(app.latest.get(&s2), Some(Latest::Asked)));
    let shown = screen(&render(&mut app, 100, 20));
    assert!(!shown.contains("loading earlier"), "{shown}");
    assert_eq!(shown.matches("The latest answer.").count(), 1, "{shown}");
    assert!(shown.contains("Answer 38."), "{shown}");
}

#[test]
fn the_hub_usage_screen_at_three_widths() {
    let mut app = fake::hub_usage();
    at_three_widths("hub_usage", &mut app);
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(
        screen.contains("j/k move  enter open  p period  r reload  esc back  ? help"),
        "{screen}"
    );
    // Work, the costliest, opens to its machines, models and days.
    press(&mut app, KeyCode::Enter);
    at_three_widths("hub_usage_open", &mut app);
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(screen.contains("machines"), "{screen}");
    assert!(screen.contains("Thu 26 Nov"), "{screen}");
}

#[test]
fn the_hub_usage_screen_asks_again_for_the_next_period() {
    let mut app = fake::hub_usage();
    let effects = app.update(key(KeyCode::Char('p')));
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            crate::app::Effect::Send {
                command: herder_protocol::CommandBody::GetHubUsage {
                    period: herder_protocol::UsagePeriod::ThirtyDays
                },
                ..
            }
        )),
        "{effects:?}"
    );
    let screen = render(&mut app, 100, 30).backend().to_string();
    assert!(screen.contains("last 30 days"), "{screen}");
}

#[test]
fn the_fleet_offers_usage_on_a_hub_only() {
    let mut app = fake::backups();
    let screen = render(&mut app, 160, 30).backend().to_string();
    assert!(!screen.contains("u usage"), "{screen}");
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    let screen = render(&mut app, 160, 30).backend().to_string();
    assert!(screen.contains("u usage"), "{screen}");
}

#[test]
fn the_web_artifacts_screen_at_three_widths() {
    let mut app = fake::web_artifacts();
    at_three_widths("web_artifacts", &mut app);
    let screen = render(&mut app, 100, 40).backend().to_string();
    for shown in [
        "on at https://artifacts.example.com",
        "listener   127.0.0.1:8080",
        "retention  365 days",
        "bucket herder-artifacts at https://0123456789abcdef.r2.cloudflare",
        "keys in the hub's environment",
        "reaches this hub over HTTPS",
        "storage refused the hub's keys",
        "Quarterly plan  3 versions · 2026-12-08",
        "Latency by region  1 version",
    ] {
        assert!(screen.contains(shown), "{shown} in {screen}");
    }
}

/// The settings `effects` set on the hub, if they set any.
fn web_set(effects: &[crate::app::Effect]) -> Option<herder_protocol::WebArtifactSettings> {
    effects.iter().find_map(|effect| match effect {
        crate::app::Effect::Send {
            command: herder_protocol::CommandBody::SetWebArtifacts { settings },
            ..
        } => Some((**settings).clone()),
        _ => None,
    })
}

#[test]
fn the_web_artifacts_screen_turns_links_off_and_sets_a_bucket_without_keys() {
    let mut app = fake::web_artifacts();
    let settings = web_set(&app.update(key(KeyCode::Char('e')))).expect("set_web_artifacts");
    assert!(!settings.enabled);
    assert_eq!(
        settings.public_url.as_deref(),
        Some("https://artifacts.example.com")
    );

    press(&mut app, KeyCode::Char('s'));
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(screen.contains("S3-compatible bucket"), "{screen}");
    let clear = || Msg::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.update(clear());
    for c in "other-bucket".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    // The endpoint and region the hub has are there to keep.
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    let settings = web_set(&app.update(key(KeyCode::Enter))).expect("set_web_artifacts");
    assert_eq!(
        settings.storage,
        herder_protocol::WebArtifactStorage::S3 {
            bucket: "other-bucket".into(),
            endpoint: Some("https://0123456789abcdef.r2.cloudflarestorage.com".into()),
            region: Some("auto".into()),
            path_style: true,
        }
    );

    // An empty bucket keeps files on the hub's disk.
    press(&mut app, KeyCode::Char('s'));
    app.update(clear());
    let settings = web_set(&app.update(key(KeyCode::Enter))).expect("set_web_artifacts");
    assert_eq!(settings.storage, herder_protocol::WebArtifactStorage::Disk);
}

#[test]
fn the_web_artifacts_screen_unpublishes_only_once_confirmed() {
    use herder_protocol::{CommandBody, CommandResult};
    let mut app = fake::web_artifacts();
    press(&mut app, KeyCode::Char('j'));
    assert!(app.update(key(KeyCode::Char('d'))).is_empty());
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(screen.contains("Unpublish Latency by region?"), "{screen}");
    assert!(app.update(key(KeyCode::Char('n'))).is_empty());
    press(&mut app, KeyCode::Char('d'));
    let effects = app.update(key(KeyCode::Char('y')));
    let (origin, artifact) = effects
        .into_iter()
        .find_map(|effect| match effect {
            crate::app::Effect::Send {
                origin,
                command: CommandBody::UnpublishArtifact { artifact_id },
                ..
            } => Some((origin, artifact_id)),
            _ => None,
        })
        .expect("unpublish_artifact");
    assert_eq!(artifact.as_str(), "01JEXAMPLECHART");
    app.update(Msg::Sent {
        origin,
        result: Ok(CommandResult::Applied),
    });
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(!screen.contains("Latency by region"), "{screen}");
    assert!(screen.contains("Quarterly plan"), "{screen}");
}

#[test]
fn deployment_config_shows_the_web_artifacts_screen_read_only() {
    use herder_protocol::{CommandBody, CommandResult, WebArtifactSettings, WebArtifacts};
    let mut app = fake::web_artifacts();
    let effects = app.update(key(KeyCode::Char('r')));
    let origin = effects
        .into_iter()
        .find_map(|effect| match effect {
            crate::app::Effect::Send {
                origin,
                command: CommandBody::GetWebArtifacts,
                ..
            } => Some(origin),
            _ => None,
        })
        .expect("get_web_artifacts");
    app.update(Msg::Sent {
        origin,
        result: Ok(CommandResult::WebArtifacts {
            web_artifacts: Box::new(WebArtifacts {
                settings: WebArtifactSettings::default(),
                deployment: true,
                storage_keys: false,
            }),
        }),
    });
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(
        screen.contains("managed by the hub's config file"),
        "{screen}"
    );
    assert!(!screen.contains("e on/off"), "{screen}");
    assert!(app.update(key(KeyCode::Char('e'))).is_empty());
    assert!(app.update(key(KeyCode::Char('l'))).is_empty());
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(!screen.contains("web listener ("), "{screen}");
}

#[test]
fn only_a_hubs_owners_open_its_web_artifacts() {
    let mut app = fake::backups();
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    let mut machines = app.machines.clone();
    for machine in &mut machines {
        machine.role = Some(herder_protocol::Role::Member);
    }
    app.update(Msg::Machines(machines));
    assert!(app.update(key(KeyCode::Char('l'))).is_empty());
    assert!(
        app.machine_panel
            .as_ref()
            .is_some_and(|panel| panel.web.is_none())
    );
}

#[test]
fn the_remote_access_screen_at_three_widths() {
    let mut app = fake::remote_access();
    at_three_widths("remote_access", &mut app);
    let screen = render(&mut app, 100, 40).backend().to_string();
    for shown in [
        "home-router  vpn.example.net:51820  up",
        "on at home.example.net:51900 · this device uses it away from home",
        "Cloudflare (account 0123456789abcdef)",
        "https://herder-relay.example.workers.dev",
        "devbox  100.101.1.2:7447",
        "system VPN · 38 ms",
    ] {
        assert!(screen.contains(shown), "{shown} in {screen}");
    }
}

#[test]
fn the_remote_access_screen_sets_the_hubs_wireguard_endpoint() {
    let mut app = fake::remote_access();
    press(&mut app, KeyCode::Char('w'));
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(screen.contains("WireGuard endpoint"), "{screen}");
    // The endpoint the hub has is there to change: ctrl-u clears it.
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    for c in "router.example.org:4500".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let effects = app.update(key(KeyCode::Enter));
    let sent = effects.iter().find_map(|effect| match effect {
        crate::app::Effect::Send {
            command: herder_protocol::CommandBody::SetRemoteAccess { settings },
            ..
        } => Some(settings.clone()),
        _ => None,
    });
    let settings = sent.expect("set_remote_access");
    assert_eq!(
        settings.wireguard,
        Some(herder_protocol::WireGuardSettings {
            port: 4500,
            endpoint: "router.example.org:4500".into(),
        })
    );
    // The rest of the hub's settings stay as they were.
    assert!(settings.cloudflare.is_some_and(|c| c.relay));
}

#[test]
fn the_remote_access_screen_keeps_a_new_cloudflare_token_before_setting_it_up() {
    use herder_protocol::{CommandBody, CommandResult};
    let mut app = fake::remote_access();
    press(&mut app, KeyCode::Char('c'));
    let effects = app.update(key(KeyCode::Enter));
    assert!(effects.is_empty(), "{effects:?}");
    for c in "zqx".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = render(&mut app, 100, 40).backend().to_string();
    assert!(
        screen.contains("•••") && !screen.contains("zqx"),
        "{screen}"
    );
    let mut effects = app.update(key(KeyCode::Enter));
    let mut commands = Vec::new();
    // The set, then the token, then the settings naming it; each answered.
    let settings = loop {
        let Some(crate::app::Effect::Send {
            origin, command, ..
        }) = effects.pop()
        else {
            panic!("no set_remote_access after {commands:?}");
        };
        let result = match &command {
            CommandBody::CreateSecretSet { .. } => Err("the set exists".to_owned()),
            CommandBody::PutSecret { .. } => Ok(CommandResult::Applied),
            CommandBody::SetRemoteAccess { settings } => break settings.clone(),
            other => panic!("unexpected {other:?}"),
        };
        commands.push(command);
        effects = app.update(Msg::Sent { origin, result });
    };
    assert!(matches!(
        &commands[..],
        [
            CommandBody::CreateSecretSet { set, .. },
            CommandBody::PutSecret { name, value, .. },
        ] if set == "cloudflare" && name == "CLOUDFLARE_API_TOKEN" && value.expose() == "zqx"
    ));
    let cloudflare = settings.cloudflare.expect("cloudflare settings");
    assert_eq!(cloudflare.account_id, "0123456789abcdef");
    assert_eq!(
        cloudflare.api_token.to_string(),
        "cloudflare/CLOUDFLARE_API_TOKEN"
    );
}

#[test]
fn the_remote_access_screen_removes_an_imported_config() {
    let mut app = fake::remote_access();
    let effects = app.update(key(KeyCode::Char('d')));
    assert!(matches!(
        &effects[..],
        [crate::app::Effect::RemoveWireGuard(id)] if id == "home-router"
    ));
}

#[test]
fn a_phone_four_rows_tall_draws_no_composer() {
    // The body gets no rows; the composer must not count up from below its top.
    let mut app = open_s2(Vec::new());
    app.focus = Focus::Transcript;
    render(&mut app, 40, 4);
    app.notice = Some("saved".into());
    render(&mut app, 40, 5);
}

#[test]
fn a_terminal_eleven_columns_wide_draws_the_header_and_sessions() {
    // The header's rows are one column wide: nothing fits one column in from either end.
    let mut app = open_s2(Vec::new());
    app.focus = Focus::Transcript;
    for width in 1..=12 {
        render(&mut app, width, 12);
    }
    app.focus = Focus::Sessions;
    for width in 1..=12 {
        render(&mut app, width, 12);
    }
}

#[test]
fn tabs_in_prompts_and_answers_show_as_four_spaces() {
    let mut app = fake::tree();
    let events = vec![
        added(
            "i1",
            ItemBody::UserMessage {
                text: "a\tb".into(),
                attachments: Vec::new(),
            },
        ),
        added(
            "i2",
            assistant("Tabbed\tprose.\n```go\nfunc f() {\n\tx := 1\t// note\n}\n```"),
        ),
    ];
    fake::feed(&mut app, "h1", "s2", update("s2", 3, events, Vec::new()));
    press(&mut app, KeyCode::Enter);
    let shown = render(&mut app, 100, 30).backend().to_string();
    for text in ["a    b", "Tabbed    prose.", "    x := 1    // note"] {
        assert!(shown.contains(text), "{text:?} in\n{shown}");
    }
}

#[test]
fn the_personal_agent_is_pinned_and_its_helper_is_a_card() {
    let mut app = fake::personal_agent();
    app.open = Some(fake::key("v", "a1"));
    app.focus = Focus::Transcript;
    narrow_and_wide("personal_agent", &mut app);
}
