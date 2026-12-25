//! A made-up fleet and session for the session view's tests, and the screenshots in the PR
//! and docs, rendered from the real window over the demo fleet the Mac app offers:
//! `cargo test -p herder-gtk screenshots -- --ignored` with a display (broadway or a
//! headless X server) writes them to `docs/screenshots/p8-8/`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{glib, graphene};
use herder_client_core::{Machine, SessionUpdate};
use herder_protocol::{
    Account, AccountId, ApprovalId, Attachment, AttachmentId, CiStatus, Event, EventBody, Item,
    ItemBody, ItemId, Mergeable, PermissionMode, PrState, Provider, PullRequest, QuestionId,
    ReviewStatus, Route, SessionHead, SessionId, SessionStatus, Timestamp, TurnId, UsageWindow,
    UserId,
};
use serde_json::json;

use crate::lists::SessionKey;
use crate::lists::tests::{created, head, machine, pr};
use crate::window::MainWindow;

/// The `images` moment's prompt's images: two the machine has, one it does not.
pub const IMAGE_WIDE: &str = "01JIMAGEWIDE";
pub const IMAGE_NARROW: &str = "01JIMAGENARROW";
pub const IMAGE_GONE: &str = "01JIMAGEGONE";
pub const ARTIFACT_SHOT: &str = "01JARTIFACTSHOT";
pub const ARTIFACT_LOG: &str = "01JARTIFACTLOG";

/// The test run the demo session published.
pub const TEST_LOG: &str = "running 12 tests\ntest api::index ... ok\ntest api::health ... ok\n\
                            test admin::login ... ok\ntest db::migrate ... ok\n\n\
                            test result: ok. 12 passed; 0 failed; finished in 0.41s\n";

/// The demo artifacts' bytes, as `get_attachment` answers.
pub fn artifact_data(id: &AttachmentId) -> Result<herder_protocol::CommandResult, String> {
    let (media_type, data) = match id.as_str() {
        ARTIFACT_SHOT => (
            "image/png",
            std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../docs/screenshots/linux-session-extras/inspector-stats.png"
            ))
            .map_err(|e| e.to_string())?,
        ),
        ARTIFACT_LOG => ("text/plain", TEST_LOG.as_bytes().to_vec()),
        _ => return Err("the machine holds no such file".to_owned()),
    };
    Ok(herder_protocol::CommandResult::Attachment {
        media_type: media_type.to_owned(),
        data: herder_protocol::Bytes(data),
    })
}

/// An item a sub-agent, the call `parent`, added.
fn nested(id: &str, parent: &str, body: ItemBody) -> EventBody {
    let mut event = item(id, "t2", body);
    if let EventBody::ItemAdded { item } = &mut event {
        item.parent_call_id = Some(ItemId::new(parent));
    }
    event
}

/// Runs the main loop for `time`, so the window lays out and draws, and then until no window is
/// between two layouts, for at most 10 s more.
pub fn settle(time: Duration) {
    let context = glib::MainContext::default();
    let end = Instant::now() + time;
    let last = end + Duration::from_secs(10);
    while Instant::now() < end || between_layouts() {
        assert!(
            Instant::now() < last,
            "a window drew no frame after changing its layout"
        );
        while context.iteration(false) {}
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether a window has just crossed a breakpoint, as when a tiling compositor resizes it:
/// libadwaita unmaps all it holds until the next frame, and draws the old layout meanwhile.
fn between_layouts() -> bool {
    gtk::Window::list_toplevels().iter().any(|window| {
        let mut bins: Vec<adw::BreakpointBin> = Vec::new();
        crate::window::find_all_for_test(window, &mut bins);
        bins.iter().any(|bin| {
            bin.is_mapped() && bin.child().is_some_and(|child| !child.is_child_visible())
        })
    })
}

fn usage(window: &str, percent: f64) -> UsageWindow {
    UsageWindow {
        window: window.to_owned(),
        used_percent: percent,
        resets_at: None,
    }
}

fn account(id: &str, provider: Provider, label: &str, usage: Vec<UsageWindow>) -> Account {
    serde_json::from_value(json!({
        "account_id": AccountId::new(id),
        "provider": provider,
        "label": label,
        "usage": usage,
    }))
    .expect("an account")
}

/// `box` with the api session and its task, and a second project.
pub fn machines(status: SessionStatus) -> Vec<Machine> {
    let api = SessionHead {
        status,
        children_need_you: 0,
        ..head("s-api", Some("github.com/acme/app"))
    };
    let tests = SessionHead {
        status: SessionStatus::Running,
        parent: Some(SessionId::new("s-api")),
        task: Some("write the tests".to_owned()),
        ..head("s-tests", Some("github.com/acme/app"))
    };
    let login = SessionHead {
        status: SessionStatus::Idle,
        ..head("s-login", Some("github.com/acme/app"))
    };
    let docs = SessionHead {
        status: SessionStatus::Running,
        ..head("s-docs", Some("github.com/acme/site"))
    };
    let mut fleet = machine("h1", "box", vec![api, tests, login, docs]);
    fleet.accounts = vec![
        account(
            "claude-main",
            Provider::Claude,
            "Claude (work)",
            vec![usage("five_hour", 38.0), usage("seven_day", 12.0)],
        ),
        account(
            "claude-alt",
            Provider::Claude,
            "Claude (personal)",
            vec![usage("five_hour", 4.0)],
        ),
        account(
            "codex-work",
            Provider::Codex,
            "Codex",
            vec![usage("daily", 91.0)],
        ),
    ];
    vec![fleet]
}

/// Events with their times: `ago` seconds before now.
fn timed(bodies: Vec<(i64, Option<&str>, EventBody)>) -> Vec<Event> {
    let now = Timestamp::now().as_second();
    bodies
        .into_iter()
        .zip(1..)
        .map(|((ago, by, body), seq)| Event {
            session_id: SessionId::new("s-api"),
            seq,
            at: Timestamp::from_second(now - ago).unwrap_or(Timestamp::UNIX_EPOCH),
            by: by.map(UserId::new),
            body,
        })
        .collect()
}

fn item(id: &str, turn: &str, body: ItemBody) -> EventBody {
    EventBody::ItemAdded {
        item: Item {
            agent_message: None,
            follow_up: None,
            parent_call_id: None,
            id: ItemId::new(id),
            turn_id: TurnId::new(turn),
            body,
        },
    }
}

fn result(id: &str, call: &str, output: &str) -> EventBody {
    item(
        id,
        "t1",
        ItemBody::ToolResult {
            call_id: ItemId::new(call),
            output: output.to_owned(),
            is_error: false,
        },
    )
}

/// The first turn of the api session: a health endpoint, as the TUI's screenshots show it.
fn first_turn() -> Vec<(i64, Option<&'static str>, EventBody)> {
    let wt = "/home/dev/.herder/worktrees/api";
    let mut created = created("/home/dev/src/app", "herder/api");
    if let EventBody::SessionCreated {
        worktree, model, ..
    } = &mut created
    {
        *worktree = wt.to_owned();
        *model = "claude-opus-4".to_owned();
    }
    vec![
        (300, None, created),
        (290, None, EventBody::TurnStarted { turn_id: TurnId::new("t1") }),
        (290, Some("dev"), item("u1", "t1", ItemBody::UserMessage {
            text: "Add a health endpoint and test it.".to_owned(),
            attachments: Vec::new(),
        })),
        (288, None, item("r1", "t1", ItemBody::Reasoning {
            text: "Where the router lives: src/api.rs builds it with Router::new.\nA GET /health returning the build version is enough for the load balancer.".to_owned(),
        })),
        (285, None, item("c1", "t1", ItemBody::ToolCall {
            name: "Read".to_owned(),
            input: json!({"file_path": format!("{wt}/src/api.rs")}),
        })),
        (285, None, result("c1r", "c1", "pub fn router() -> Router { … }")),
        (283, None, item("c2", "t1", ItemBody::ToolCall {
            name: "Grep".to_owned(),
            input: json!({"pattern": "Router::new", "path": format!("{wt}/src")}),
        })),
        (283, None, result("c2r", "c2", "Found 3 files\nsrc/api.rs\nsrc/main.rs\nsrc/admin.rs")),
        (270, None, item("c3", "t1", ItemBody::ToolCall {
            name: "Edit".to_owned(),
            input: json!({
                "file_path": format!("{wt}/src/api.rs"),
                "old_string": "pub fn router() -> Router {\n    Router::new()\n        .route(\"/\", get(index))\n}\n",
                "new_string": "pub fn router() -> Router {\n    Router::new()\n        .route(\"/\", get(index))\n        .route(\"/health\", get(health))\n}\n\n/// 200 with the build version, for load balancers.\nasync fn health() -> &'static str {\n    env!(\"CARGO_PKG_VERSION\")\n}\n",
            }),
        })),
        (269, None, result("c3r", "c3", "ok")),
        (240, None, item("c4", "t1", ItemBody::ToolCall {
            name: "Bash".to_owned(),
            input: json!({"command": "cargo test --workspace", "description": "Run the tests"}),
        })),
        (220, None, result("c4r", "c4", "running 12 tests\ntest api::index ... ok\ntest api::health ... ok\ntest admin::login ... ok\ntest admin::logout ... ok\ntest db::migrate ... ok\ntest db::pool ... ok\ntest db::seed ... ok\ntest jobs::queue ... ok\ntest jobs::retry ... ok\ntest jobs::cancel ... ok\ntest web::assets ... ok\ntest web::routes ... ok\n\ntest result: ok. 12 passed; 0 failed")),
        (215, None, item("c5", "t1", ItemBody::ToolCall {
            name: "TodoWrite".to_owned(),
            input: json!({"todos": [
                {"content": "Add the route", "status": "completed"},
                {"content": "Test it", "status": "completed"},
                {"content": "Document it", "status": "in_progress"},
                {"content": "Open a PR", "status": "pending"},
            ]}),
        })),
        (215, None, result("c5r", "c5", "ok")),
        (210, None, EventBody::ChildSpawned {
            child_session_id: SessionId::new("s-tests"),
            host_id: None,
            task: "write the tests".to_owned(),
        }),
        (200, None, item("a1", "t1", ItemBody::AssistantMessage {
            text: "I added `GET /health`; it returns **200** with the build version so load balancers can probe it.\n\n- one route in `src/api.rs`\n- one test, in a child session".to_owned(),
        })),
        (198, None, EventBody::TurnCompleted { turn_id: TurnId::new("t1"), usage: None }),
        (150, None, EventBody::PrLinked {
            pr: PullRequest {
                title: "Add a health endpoint".to_owned(),
                head_branch: Some("herder/api".to_owned()),
                review: ReviewStatus::Required,
                ..pr(12, PrState::Open, CiStatus::Passing)
            },
        }),
        (120, None, EventBody::PrLinked {
            pr: PullRequest {
                title: "Document the health endpoint".to_owned(),
                head_branch: Some("herder/api-docs".to_owned()),
                mergeable: Mergeable::Unknown,
                ..pr(9, PrState::Draft, CiStatus::Pending)
            },
        }),
    ]
}

/// A question long enough to scroll in its pinned card, its choices described under it.
pub const LONG_QUESTION: &str = "The Watch app can talk to the daemon through the iPhone app \
(WatchConnectivity), with no server or protocol changes. Notifications and the widget need an \
Apple push relay on the hub, which is its own piece of work, and a complication needs the \
timeline the widget already builds. Recording on the Watch and sending the audio to the phone \
works offline, but transcribing it there needs the phone in reach.

The relay and push would each take a week; the standalone app needs the hub reachable from \
the internet, which most homelabs are not, and its own login on the Watch.

Which should the first version ship?

- **Phone relay only (Recommended)**: Ship the voice session through the phone; no hub work
- **Phone relay and push**: Also build the push relay, so the Watch wakes on a question
- **Standalone Watch app**: The Watch talks to the hub over Wi-Fi or cellular itself
- **Mock only**: A clickable mock in the Mac app, to decide before building anything";

/// The agents the `reports` moment spawns after the tests' child: when, and their tasks.
pub const REPORTING_CHILDREN: [(i64, &str, &str); 4] = [
    (190, "s-changelog", "Update the changelog"),
    (189, "s-cargo", "Bump the cargo group"),
    (188, "s-notes", "Write the release notes"),
    (187, "s-ios", "Check the iOS build on a simulator"),
];

/// The fleet of the `reports` moment: the api session's five agents idle, the iOS build's in
/// `ios`.
pub fn reports_fleet(ios: SessionStatus) -> Vec<Machine> {
    let mut machines = machines(SessionStatus::Idle);
    machines[0].sessions[1].status = SessionStatus::Idle;
    machines[0].sessions[1].title = Some("Write the tests".to_owned());
    for (_, id, task) in REPORTING_CHILDREN {
        machines[0].sessions.push(SessionHead {
            status: if id == "s-ios" {
                ios
            } else {
                SessionStatus::Idle
            },
            parent: Some(SessionId::new("s-api")),
            task: Some(task.to_owned()),
            title: Some(task.to_owned()),
            ..head(id, Some("github.com/acme/app"))
        });
    }
    machines
}

/// The api session at one of the moments the screenshots show.
pub fn moment(name: &str) -> (SessionStatus, SessionUpdate) {
    let mut bodies = first_turn();
    let mut streaming = Vec::new();
    let status = match name {
        "chat" => {
            bodies.push((
                40,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((
                40,
                Some("dev"),
                item(
                    "u2",
                    "t2",
                    ItemBody::UserMessage {
                        text: "Good. Now document the endpoint in the README.".to_owned(),
                        attachments: Vec::new(),
                    },
                ),
            ));
            streaming.push(Item {
                agent_message: None,
                follow_up: None,
                parent_call_id: None,
                id: ItemId::new("a2"),
                turn_id: TurnId::new("t2"),
                body: ItemBody::AssistantMessage {
                    text: "Adding a **Health checks** section to `README.md`, after".to_owned(),
                },
            });
            SessionStatus::Running
        }
        "failed" => {
            bodies.push((
                40,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((
                40,
                Some("dev"),
                item(
                    "u2",
                    "t2",
                    ItemBody::UserMessage {
                        text: "Good. Now document the endpoint in the README.".to_owned(),
                        attachments: Vec::new(),
                    },
                ),
            ));
            bodies.push((
                30,
                None,
                EventBody::TurnFailed {
                    turn_id: TurnId::new("t2"),
                    error: herder_protocol::TurnError {
                        class: herder_protocol::ErrorClass::LimitReached,
                        message:
                            "Claude usage limit reached · your limit resets 5:20pm (Europe/Vilnius)"
                                .to_owned(),
                    },
                },
            ));
            SessionStatus::Idle
        }
        "artifacts" => {
            bodies.push((
                60,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((
                60,
                Some("dev"),
                item(
                    "u2",
                    "t2",
                    ItemBody::UserMessage {
                        text: "Show me the inspector's stats and the test run.".to_owned(),
                        attachments: Vec::new(),
                    },
                ),
            ));
            let file = |id: &str, name: &str, size: u64| Attachment {
                attachment_id: AttachmentId::new(id),
                media_type: "application/octet-stream".to_owned(),
                name: Some(name.to_owned()),
                size,
            };
            bodies.push((
                40,
                None,
                EventBody::ArtifactPublished {
                    title: "Inspector stats after the change".to_owned(),
                    attachment: file(ARTIFACT_SHOT, "inspector-stats.png", 96 * 1024),
                    version: None,
                    url: Some("https://herder.sh/a/art_7f3k2".to_owned()),
                    expires_at: None,
                },
            ));
            bodies.push((
                30,
                None,
                EventBody::ArtifactPublished {
                    title: "Test run".to_owned(),
                    attachment: file(ARTIFACT_LOG, "test-run.log", TEST_LOG.len() as u64),
                    version: None,
                    url: None,
                    expires_at: None,
                },
            ));
            bodies.push((
                20,
                None,
                item(
                    "a2",
                    "t2",
                    ItemBody::AssistantMessage {
                        text: "Both are above: the stats page, and the test run, all 12 passing."
                            .to_owned(),
                    },
                ),
            ));
            bodies.push((
                18,
                None,
                EventBody::TurnCompleted {
                    turn_id: TurnId::new("t2"),
                    usage: None,
                },
            ));
            SessionStatus::Idle
        }
        "subagents" => {
            bodies.push((
                90,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((90, Some("dev"), item("u2", "t2", ItemBody::UserMessage {
                text: "Find where health checks are routed, and what the load balancer expects."
                    .to_owned(),
                attachments: Vec::new(),
            })));
            bodies.push((
                88,
                None,
                item(
                    "ag1",
                    "t2",
                    ItemBody::ToolCall {
                        name: "Agent".to_owned(),
                        input: json!({
                            "description": "Find the health route",
                            "subagent_type": "Explore",
                            "model": "haiku",
                            "prompt": "Look through src/ for where the router is built and where a \
                                       health route would go. Report the file and the function.",
                        }),
                    },
                ),
            ));
            bodies.push((
                86,
                None,
                nested(
                    "n1",
                    "ag1",
                    ItemBody::AssistantMessage {
                        text: "Searching for the router.".to_owned(),
                    },
                ),
            ));
            bodies.push((85, None, nested("n2", "ag1", ItemBody::ToolCall {
                name: "Grep".to_owned(),
                input: json!({"pattern": "Router::new", "path": "/home/dev/.herder/worktrees/api/src"}),
            })));
            bodies.push((
                84,
                None,
                nested(
                    "n2r",
                    "ag1",
                    ItemBody::ToolResult {
                        call_id: ItemId::new("n2"),
                        output: "Found 1 file\nsrc/api.rs".to_owned(),
                        is_error: false,
                    },
                ),
            ));
            bodies.push((
                60,
                None,
                item(
                    "ag1r",
                    "t2",
                    ItemBody::ToolResult {
                        call_id: ItemId::new("ag1"),
                        output:
                            "The router is built in `src/api.rs`, in `router()`. A `/health` route \
                         goes next to `/`."
                                .to_owned(),
                        is_error: false,
                    },
                ),
            ));
            bodies.push((58, None, item("ag2", "t2", ItemBody::ToolCall {
                name: "Agent".to_owned(),
                input: json!({
                    "description": "Read the load balancer config",
                    "subagent_type": "Explore",
                    "prompt": "Find what path and status the load balancer's health check expects.",
                }),
            })));
            SessionStatus::Running
        }
        "approval" => {
            bodies.push((
                40,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((
                40,
                Some("dev"),
                item(
                    "u2",
                    "t2",
                    ItemBody::UserMessage {
                        text: "Good. Now remove the old target directory.".to_owned(),
                        attachments: Vec::new(),
                    },
                ),
            ));
            bodies.push((14, None, item("c6", "t2", ItemBody::ToolCall {
                name: "Bash".to_owned(),
                input: json!({"command": "rm -rf target/", "description": "Remove the old build output"}),
            })));
            bodies.push((
                12,
                None,
                EventBody::ApprovalRequested {
                    approval_id: ApprovalId::new("ap1"),
                    turn_id: TurnId::new("t2"),
                    tool_call_id: ItemId::new("c6"),
                    summary: "Remove the old build output".to_owned(),
                    routed_to: Route::User,
                    secret: None,
                    secret_request: None,
                    reason: None,
                },
            ));
            SessionStatus::NeedsYou
        }
        "question" => {
            bodies.push((
                60,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((
                60,
                Some("dev"),
                item(
                    "u2",
                    "t2",
                    ItemBody::UserMessage {
                        text: "Document the endpoint too.".to_owned(),
                        attachments: Vec::new(),
                    },
                ),
            ));
            bodies.push((
                30,
                None,
                EventBody::QuestionAsked {
                    question_id: QuestionId::new("q1"),
                    turn_id: TurnId::new("t2"),
                    text: "Which heading level should the API page use?".to_owned(),
                    choices: vec![
                        "h2 under Reference".to_owned(),
                        "h1, its own page".to_owned(),
                    ],
                    routed_to: Route::User,
                    multi_select: false,
                    reason: None,
                },
            ));
            SessionStatus::NeedsYou
        }
        "questions" => {
            bodies.push((
                40,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            for (id, text, choices) in [
                (
                    "q1",
                    "Which heading level should the API page use?",
                    ["h2 under Reference", "h1, its own page"],
                ),
                (
                    "q2",
                    "Should the page list the error codes?",
                    ["Yes, in a table", "No, link to them"],
                ),
            ] {
                bodies.push((
                    30,
                    None,
                    EventBody::QuestionAsked {
                        question_id: QuestionId::new(id),
                        turn_id: TurnId::new("t2"),
                        text: text.to_owned(),
                        choices: choices.map(str::to_owned).to_vec(),
                        routed_to: Route::User,
                        multi_select: false,
                        reason: None,
                    },
                ));
            }
            SessionStatus::NeedsYou
        }
        "long-question" => {
            bodies.push((
                40,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            bodies.push((
                30,
                None,
                EventBody::QuestionAsked {
                    question_id: QuestionId::new("q1"),
                    turn_id: TurnId::new("t2"),
                    text: LONG_QUESTION.to_owned(),
                    choices: vec![
                        "Phone relay only (Recommended)".to_owned(),
                        "Phone relay and push".to_owned(),
                        "Standalone Watch app".to_owned(),
                        "Mock only".to_owned(),
                    ],
                    routed_to: Route::User,
                    multi_select: false,
                    reason: None,
                },
            ));
            SessionStatus::NeedsYou
        }
        "images" => {
            bodies.push((
                60,
                None,
                EventBody::TurnStarted {
                    turn_id: TurnId::new("t2"),
                },
            ));
            let attachment = |id: &str, media_type: &str| Attachment {
                attachment_id: AttachmentId::new(id),
                media_type: media_type.to_owned(),
                name: None,
                size: 0,
            };
            bodies.push((
                60,
                Some("dev"),
                item(
                    "u2",
                    "t2",
                    ItemBody::UserMessage {
                        text: "The PR list looks off next to the chat: compare the two. Match \
                               the chat's spacing."
                            .to_owned(),
                        attachments: vec![
                            attachment(IMAGE_WIDE, "image/png"),
                            attachment(IMAGE_NARROW, "image/png"),
                            attachment(IMAGE_GONE, "image/jpeg"),
                        ],
                    },
                ),
            ));
            bodies.push((20, None, item("a2", "t2", ItemBody::AssistantMessage {
                text: "The list's rows pad 9 px where the chat's cards pad 10, and its headings sit 3 px higher. I aligned both to the chat's 6 px grid.".to_owned(),
            })));
            bodies.push((
                18,
                None,
                EventBody::TurnCompleted {
                    turn_id: TurnId::new("t2"),
                    usage: None,
                },
            ));
            SessionStatus::Idle
        }
        "switched" => {
            bodies.push((
                90,
                Some("dev"),
                EventBody::PermissionModeChanged {
                    mode: PermissionMode::AutoEdit,
                },
            ));
            bodies.push((
                80,
                Some("dev"),
                EventBody::ProviderSwitched {
                    provider: Provider::Codex,
                    account_id: AccountId::new("codex-work"),
                    model: "gpt-5-codex".to_owned(),
                },
            ));
            SessionStatus::Idle
        }
        "reports" => {
            for (ago, id, task) in REPORTING_CHILDREN {
                bodies.push((
                    ago,
                    None,
                    EventBody::ChildSpawned {
                        child_session_id: SessionId::new(id),
                        host_id: None,
                        task: task.to_owned(),
                    },
                ));
            }
            // The changelog's first report comes first; its second, after the tests'.
            for (ago, id, summary) in [
                (
                    100,
                    "s-changelog",
                    "Drafted the 0.29 entries from the PRs merged since 0.28.0.",
                ),
                (
                    90,
                    "s-tests",
                    "## Tests\n\nAdded a test for `GET /health`; `cargo test` passes.",
                ),
                (
                    80,
                    "s-changelog",
                    "## Changelog\n\n- Added the 0.29 section\n- Grouped the fixes by app\n- Linked every PR",
                ),
                (
                    70,
                    "s-cargo",
                    "Bumped 14 crates; `cargo test --workspace` passes. Opened #13.",
                ),
                (
                    60,
                    "s-notes",
                    "The release notes are in docs/releases/0.29.md, ready for review.",
                ),
            ] {
                bodies.push((
                    ago,
                    None,
                    EventBody::ChildReported {
                        child_session_id: SessionId::new(id),
                        turn_id: TurnId::new("c1"),
                        summary: summary.to_owned(),
                    },
                ));
            }
            SessionStatus::Idle
        }
        _ => SessionStatus::Idle,
    };
    (
        status,
        SessionUpdate {
            events: timed(bodies),
            streaming,
        },
    )
}

/// Renders `widget` as it is drawn now to `path`, at twice its size.
pub fn capture(widget: &impl IsA<gtk::Widget>, path: &Path) {
    let widget = widget.as_ref();
    let (width, height) = (widget.width() as f32, widget.height() as f32);
    let paintable = gtk::WidgetPaintable::new(Some(widget));
    // A widget has something to paint once a frame drew it, which a display without a
    // client may hold back: ask for frames until one comes.
    let mut tries = 0;
    let node = loop {
        let snapshot = gtk::Snapshot::new();
        snapshot.scale(2.0, 2.0);
        paintable.snapshot(&snapshot, f64::from(width), f64::from(height));
        if let Some(node) = snapshot.to_node() {
            break node;
        }
        tries += 1;
        assert!(tries < 50, "the widget never draws");
        widget.queue_draw();
        settle(Duration::from_millis(100));
    };
    let renderer = widget
        .native()
        .and_then(|native| native.renderer())
        .expect("the widget is realized");
    let texture = renderer.render_texture(
        node,
        Some(&graphene::Rect::new(0.0, 0.0, width * 2.0, height * 2.0)),
    );
    texture
        .save_to_png(path)
        .expect("the screenshot is written");
}

fn out_dir(todo: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../docs/screenshots/{todo}"));
    std::fs::create_dir_all(&dir).expect("the screenshot dir");
    dir
}

/// The window over the demo fleet, as `herder-gtk --demo` opens it, laid out and drawn.
fn demo_window(client: &herder_client_core::Client) -> MainWindow {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let window = MainWindow::new(None);
    crate::app::wire(&window, client);
    window.present();
    window.set_size(1440, 900);
    settle(Duration::from_millis(2500));
    window.flush();
    settle(Duration::from_millis(500));
    window
}

/// The window over the demo fleet, as `herder-gtk --demo` opens it: the Board, a session
/// waiting on an approval, a running task tree, and the machines.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("p8-8");
    let window = demo_window(&client);
    capture(&window.root(), &dir.join("board.png"));

    let machines = client.machines();
    let find = |title: &str| {
        machines.iter().find_map(|machine| {
            machine
                .sessions
                .iter()
                .find(|head| head.title.as_deref() == Some(title))
                .map(|head| SessionKey {
                    host_id: machine.host_id.clone(),
                    session_id: head.session_id.clone(),
                })
        })
    };
    for (title, name) in [
        ("Upgrade date-fns to v4", "approval"),
        ("Roll out 30-day log retention", "task"),
        ("Fix the flaky checkout e2e test", "done"),
    ] {
        let Some(key) = find(title) else {
            panic!("the demo has no session {title}");
        };
        window.open(&key);
        settle(Duration::from_millis(1200));
        window.scroll_to_end();
        settle(Duration::from_millis(400));
        capture(&window.root(), &dir.join(format!("session-{name}.png")));
    }
    window.pick_for_test(crate::lists::Section::Hub);
    window.hub_section_for_test(crate::hub::Section::Machines);
    settle(Duration::from_millis(600));
    capture(&window.root(), &dir.join("machines.png"));
    window.pick_for_test(crate::lists::Section::Board);
    window.set_size(900, 800);
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("medium.png"));
    window.set_size(420, 800);
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("narrow-session.png"));
    window.show_list();
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("narrow.png"));
}

/// A scheduled job's run in the demo fleet: left out of the Board and of its project's
/// sessions, and opened as its job's run history opens it:
/// `cargo test -p herder-gtk scheduled_run_screenshots -- --ignored` writes them to
/// `docs/screenshots/p36-15/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn scheduled_run_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("p36-15");
    let window = demo_window(&client);
    let machines = client.machines();
    let (host_id, run) = machines
        .iter()
        .find_map(|machine| {
            let head = machine
                .sessions
                .iter()
                .find(|head| head.schedule_run.is_some())?;
            Some((machine.host_id.clone(), head.session_id.clone()))
        })
        .expect("the demo has a scheduled run");
    capture(&window.root(), &dir.join("board.png"));
    let api = machines
        .iter()
        .flat_map(|machine| &machine.projects)
        .find(|project| project.name == "api")
        .expect("the demo's api project");
    window.pick_for_test(crate::lists::Section::Project(api.project_id.clone()));
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("project.png"));
    window.open_run(&host_id, &run);
    settle(Duration::from_millis(1200));
    window.scroll_to_end();
    settle(Duration::from_millis(400));
    capture(&window.root(), &dir.join("run.png"));
}

/// Hub over the demo fleet, its hub offering herder's WireGuard, and a machine's page:
/// `cargo test -p herder-gtk hub_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-hub/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn hub_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("linux-hub");
    let window = demo_window(&client);
    // The demo's hub does not say what it offers: it offers WireGuard here.
    let demo = client.clone();
    window.set_sender(std::rc::Rc::new(move |host_id, command| {
        let client = demo.clone();
        Box::pin(async move {
            if command == herder_protocol::CommandBody::GetRemoteAccess {
                let remote_access = serde_json::from_value(json!({
                    "settings": { "wireguard": { "port": 51900, "endpoint": "home.example.net:51900" } },
                    "wireguard": { "endpoint": "home.example.net:51900", "enrolled": true },
                }))
                .expect("remote access");
                return Ok(herder_protocol::CommandResult::RemoteAccess {
                    remote_access: Box::new(remote_access),
                });
            }
            client
                .send(host_id, command)
                .await
                .map_err(|err| err.to_string())
        })
    }));
    window.pick_for_test(crate::lists::Section::Hub);
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("hub.png"));
    let devbox = client
        .machines()
        .into_iter()
        .find(|machine| machine.name == "devbox")
        .expect("the demo's devbox");
    window.open_machine(&devbox.host_id);
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("machine.png"));
}

/// Integrations over the demo fleet, in dark and light, Slack's page, a bot's page, and Add
/// Bot from Slack's Add:
/// `cargo test -p herder-gtk integrations_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-integrations/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn integrations_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("linux-integrations");
    let window = demo_window(&client);
    window.pick_for_test(crate::lists::Section::Integrations);
    let style = adw::StyleManager::default();
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        settle(Duration::from_millis(1200));
        capture(
            &window.root(),
            &dir.join(format!("integrations-{name}.png")),
        );
    }
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        window.integrations_pop_for_test();
        settle(Duration::from_millis(200));
        window
            .integrations_row("Slack")
            .expect("Slack's row")
            .emit_activate();
        settle(Duration::from_millis(1000));
        capture(&window.root(), &dir.join(format!("slack-{name}.png")));
    }
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    let devbox = client
        .machines()
        .into_iter()
        .find(|machine| machine.name == "devbox")
        .expect("the demo's devbox");
    window.open_bot(&devbox.host_id, &herder_protocol::BotId::new("trash-can"));
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("bot.png"));
    window.integrations_pop_for_test();
    window
        .integrations_row("Slack")
        .expect("Slack's row")
        .emit_activate();
    settle(Duration::from_millis(400));
    let page = window.integrations_page_for_test().expect("Slack's page");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Add"))
        .expect("Slack's Add")
        .emit_clicked();
    settle(Duration::from_millis(800));
    let texts = window.window_texts();
    assert!(
        texts.iter().any(|text| text == "Add a Slack bot"),
        "{texts:?}"
    );
    capture(&window.dialog(), &dir.join("add-bot.png"));
}

/// Web artifacts in Integrations, on a bucket, with a second hub too old for them that is not
/// listed and a third out of reach; the page of the hubs; and a hub's page with a check that
/// found the storage's keys refused:
/// `cargo test -p herder-gtk web_artifacts_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-web-artifacts/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn web_artifacts_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-web-artifacts");
    let window = MainWindow::new(None);
    let serves = crate::view_tests::web_artifacts_sender(
        std::rc::Rc::default(),
        herder_protocol::WebArtifactSettings {
            enabled: true,
            listen: Some("127.0.0.1:8080".to_owned()),
            public_url: Some("https://artifacts.example.com".to_owned()),
            retention_days: Some(365),
            storage: herder_protocol::WebArtifactStorage::S3 {
                bucket: "herder-artifacts".to_owned(),
                endpoint: Some("https://0123.r2.cloudflarestorage.com".to_owned()),
                region: Some("auto".to_owned()),
                path_style: true,
            },
        },
        false,
    );
    // office-hub is the user's too, but its herder is too old for web artifacts: it gets no row.
    window.set_sender(std::rc::Rc::new(
        move |host_id: herder_protocol::HostId, command: herder_protocol::CommandBody| {
            if host_id == herder_protocol::HostId::new("office-hub")
                && matches!(command, herder_protocol::CommandBody::GetWebArtifacts)
            {
                return Box::pin(async { Err(crate::app::NEWER_HERDER.to_owned()) });
            }
            serves(host_id, command)
        },
    ));
    // A third hub of the user's, draugelis, can't be reached: listed, steadily, as such.
    let mut machines = crate::view_tests::two_hubs();
    machines[1].role = Some(herder_protocol::Role::Owner);
    let mut draugelis = crate::lists::tests::machine("draugelis", "draugelis", Vec::new());
    draugelis.hosts.clone_from(&machines[0].hosts);
    draugelis.connection = herder_client_core::ConnectionState::Disconnected {
        error: "timed out".to_owned(),
    };
    machines.push(draugelis);
    window.show_machines(&machines);
    window.present();
    window.set_size(1200, 760);
    window.pick_for_test(crate::lists::Section::Integrations);
    let style = adw::StyleManager::default();
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        window.integrations_pop_for_test();
        settle(Duration::from_millis(1200));
        capture(
            &window.root(),
            &dir.join(format!("integrations-{name}.png")),
        );
        window
            .integrations_row("Web artifacts")
            .expect("the web artifacts row")
            .emit_activate();
        settle(Duration::from_millis(800));
        capture(&window.root(), &dir.join(format!("hubs-{name}.png")));
    }
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    window
        .integrations_row("home-hub")
        .expect("home-hub's row")
        .emit_activate();
    settle(Duration::from_millis(800));
    let page = window
        .integrations_page_for_test()
        .expect("the web artifacts page");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Check"))
        .expect("Check")
        .emit_clicked();
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        let mut scrolls: Vec<gtk::ScrolledWindow> = Vec::new();
        crate::window::find_all_for_test(page.upcast_ref(), &mut scrolls);
        let scroll = scrolls.first().expect("the page scrolls");
        scroll.vadjustment().set_value(0.0);
        settle(Duration::from_millis(1200));
        capture(
            &window.root(),
            &dir.join(format!("web-artifacts-{name}.png")),
        );
        // Then its end: the check and what the hub publishes.
        let end = scroll.vadjustment();
        end.set_value(end.upper());
        settle(Duration::from_millis(800));
        capture(
            &window.root(),
            &dir.join(format!("web-artifacts-published-{name}.png")),
        );
    }
}

/// Web artifacts the hub's config file manages: the note on how to set them in the app, then
/// the settings read-only:
/// `cargo test -p herder-gtk web_artifacts_config_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-web-artifacts/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn web_artifacts_config_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-web-artifacts");
    let window = MainWindow::new(None);
    window.set_sender(crate::view_tests::web_artifacts_sender(
        std::rc::Rc::default(),
        herder_protocol::WebArtifactSettings {
            enabled: true,
            listen: Some("127.0.0.1:8080".to_owned()),
            public_url: Some("https://artifacts.example.com".to_owned()),
            retention_days: Some(365),
            storage: herder_protocol::WebArtifactStorage::Disk,
        },
        true,
    ));
    window.show_machines(&crate::view_tests::two_hubs());
    window.present();
    window.set_size(1200, 760);
    window.pick_for_test(crate::lists::Section::Integrations);
    settle(Duration::from_millis(800));
    window
        .integrations_row("Web artifacts")
        .expect("the web artifacts row")
        .emit_activate();
    let style = adw::StyleManager::default();
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        settle(Duration::from_millis(1200));
        capture(
            &window.root(),
            &dir.join(format!("web-artifacts-config-{name}.png")),
        );
    }
}

/// Welcome, on a device with no machines:
/// `cargo test -p herder-gtk welcome_screenshot -- --ignored` writes it to
/// `docs/screenshots/linux-welcome/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn welcome_screenshot() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-welcome");
    let window = MainWindow::new(None);
    window.show_machines(&[]);
    window.present();
    window.set_size(1440, 900);
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("welcome.png"));
}

/// A long question pinned over the session, its text scrolled to its end and its choices in
/// view, at the window's full and narrow widths:
/// `cargo test -p herder-gtk question_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-question/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn question_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-question");
    let window = MainWindow::new(None);
    let (status, update) = moment("long-question");
    window.show_machines(&machines(status));
    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: herder_protocol::SessionId::new("s-api"),
    };
    window.apply(&key, &update);
    window.open(&key);
    window.present();
    for (width, height, name) in [(1100, 760, "wide"), (420, 760, "narrow")] {
        window.set_size(width, height);
        settle(Duration::from_millis(1200));
        capture(&window.root(), &dir.join(format!("question-{name}.png")));
    }
}

/// Two questions asked together: the second, with Back after the first was answered, then the
/// first again, its answer marked: `cargo test -p herder-gtk question_back_screenshots --
/// --ignored` writes them to `docs/screenshots/linux-question-back/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn question_back_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-question-back");
    let window = MainWindow::new(None);
    let (status, update) = moment("questions");
    window.show_machines(&machines(status));
    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: herder_protocol::SessionId::new("s-api"),
    };
    window.apply(&key, &update);
    window.open(&key);
    window.present();
    window.set_size(900, 640);
    settle(Duration::from_millis(800));
    window.session_view().answer_choice(0);
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("second-question.png"));
    window.session_view().go_back();
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("back-to-first.png"));
}

/// A machine's page over the demo fleet, its sections answered as a machine linked to the
/// demo's hub answers them: `cargo test -p herder-gtk machine_page_screenshots -- --ignored`
/// writes it to `docs/screenshots/linux-machine-page/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn machine_page_screenshots() {
    use herder_protocol::{CommandBody, CommandResult};
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("linux-machine-page");
    let window = demo_window(&client);
    let machines = client.machines();
    let hub = machines
        .iter()
        .find(|machine| crate::hub::is_hub(machine))
        .expect("the demo's hub")
        .clone();
    let devbox_id = machines
        .iter()
        .find(|machine| machine.name == "devbox")
        .expect("the demo's devbox")
        .host_id
        .clone();
    let demo = client.clone();
    window.set_sender(std::rc::Rc::new(move |host_id, command| {
        let client = demo.clone();
        let hub = hub.clone();
        let devbox_id = devbox_id.clone();
        Box::pin(async move {
            let answer = match &command {
                CommandBody::GetSettings => {
                    let github = serde_json::from_value(json!({
                        "name": "github", "enabled": true,
                        "transport": { "type": "stdio", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
                    }))
                    .expect("a server");
                    let linear = serde_json::from_value(json!({
                        "name": "linear", "enabled": false,
                        "transport": { "type": "http", "url": "https://mcp.linear.app/mcp" },
                    }))
                    .expect("a server");
                    CommandResult::Settings {
                        settings: Box::new(crate::view_tests::settings(
                            vec![github, linear],
                            vec!["home.example.net:7447".to_owned()],
                        )),
                        restart_required: false,
                        data_dir: "/var/lib/herder".to_owned(),
                        is_hub: false,
                    }
                }
                CommandBody::GetHubLink => CommandResult::HubLink {
                    is_hub: false,
                    hub: Some(herder_protocol::LinkedHub {
                        address: hub.addresses.first().cloned().unwrap_or_default(),
                        fingerprint: hub.fingerprint.clone(),
                        backup: true,
                        secrets: true,
                        cliproxyapi: None,
                    }),
                    volume: None,
                    local_hub: false,
                },
                CommandBody::GetHubWork => CommandResult::HubWork {
                    settings: herder_protocol::HubWorkSettings {
                        max_permission: herder_protocol::PermissionMode::AutoEdit,
                        always_on: true,
                    },
                },
                CommandBody::ListSecrets => CommandResult::Secrets {
                    sets: vec![herder_protocol::SecretSet {
                        name: "prod".to_owned(),
                        hosts: vec![devbox_id.clone()],
                        host_use: Vec::new(),
                    }],
                    secrets: Vec::new(),
                },
                _ => {
                    return client
                        .send(host_id, command)
                        .await
                        .map_err(|err| err.to_string());
                }
            };
            Ok(answer)
        })
    }));
    window.pick_for_test(crate::lists::Section::Hub);
    settle(Duration::from_millis(800));
    let devbox = machines
        .iter()
        .find(|machine| machine.name == "devbox")
        .expect("the demo's devbox");
    window.open_machine(&devbox.host_id);
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("machine.png"));
    // Hub work: the highest permission for it, scrolled into view.
    let mut rows: Vec<adw::ComboRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut rows);
    if let Some(row) = rows
        .iter()
        .find(|row| row.title() == "Highest permission for hub work")
    {
        row.grab_focus();
        settle(Duration::from_millis(800));
        capture(&window.root(), &dir.join("machine-hub-work.png"));
    }
    // Forgetting the machine, and removing one of its accounts: each says what goes, from
    // where, and how to get it back.
    let press = |label: &str| {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut buttons);
        if let Some(button) = buttons
            .iter()
            .rev()
            .find(|button| button.label().as_deref() == Some(label))
        {
            button.emit_clicked();
        }
        settle(Duration::from_millis(600));
    };
    let shoot_dialog = |shot: &str| {
        let mut dialogs: Vec<adw::Dialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        if let Some(dialog) = dialogs.into_iter().rfind(|dialog| dialog.is_mapped()) {
            capture(&dialog, &dir.join(shot));
            dialog.close();
            settle(Duration::from_millis(300));
        }
    };
    // A stand-in for the profile, which the demo window has none of: Forget only asks here.
    window.set_ops(std::rc::Rc::new(crate::view_tests::RemoteOps(
        std::rc::Rc::default(),
    )));
    if let Some(remove) = window.machines_buttons("Remove account…").first() {
        remove.emit_clicked();
        settle(Duration::from_millis(600));
        shoot_dialog("machine-remove-account.png");
    }
    press("Forget…");
    shoot_dialog("machine-forget.png");
    for row in window.hub_rows() {
        if let Ok(addresses) = row.downcast::<adw::ExpanderRow>() {
            addresses.set_expanded(true);
        }
    }
    settle(Duration::from_millis(400));
    // The rest of the page, a window's height at a time.
    let mut part = 2;
    while window.hub_scroll_to(f64::from(part - 1) * 700.0) {
        settle(Duration::from_millis(600));
        capture(&window.root(), &dir.join(format!("machine-{part}.png")));
        part += 1;
    }
    // Long names at a narrow width, offline: nothing may clip or wrap under its neighbour.
    let mut stressed = machines.clone();
    if let Some(devbox) = stressed.iter_mut().find(|m| m.name == "devbox") {
        devbox.name = "build-server-in-the-basement-rack-02".to_owned();
        devbox.connection = herder_client_core::ConnectionState::Disconnected {
            error: "connection refused by build-server-in-the-basement-rack-02.tailnet.ts.net"
                .to_owned(),
        };
        if let Some(account) = devbox.accounts.first_mut() {
            account.label = "Personal subscription with a long label".to_owned();
            account.email = Some("firstname.lastname.longer@example-company.com".to_owned());
        }
        if let Some(account) = devbox.accounts.get_mut(1) {
            account.email = Some("team-shared-login@example-company.com".to_owned());
            account.hub_login = Some("team".to_owned());
        }
    }
    window.show_machines(&stressed);
    window.set_size(760, 900);
    window.hub_scroll_to(0.0);
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("machine-long.png"));
}

/// The composer at the foot of the api session, wide and narrow: empty, with a prompt typed,
/// and during a turn, with Stop.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn composer_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-composer");
    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: herder_protocol::SessionId::new("s-api"),
    };
    for (moment_name, text, state) in [
        ("switched", "", "empty"),
        ("switched", "Fix the flaky test", "text"),
        ("chat", "", "stop"),
    ] {
        let window = MainWindow::new(None);
        let (status, update) = moment(moment_name);
        window.show_machines(&machines(status));
        window.apply(&key, &update);
        window.open(&key);
        window.session_view().type_prompt(text);
        window.present();
        for (width, height, name) in [(1100, 760, "wide"), (420, 760, "narrow")] {
            window.set_size(width, height);
            settle(Duration::from_millis(1200));
            capture(
                &window.root(),
                &dir.join(format!("composer-{name}-{state}.png")),
            );
        }
        window.root().close();
    }
}

/// The cheat sheet and Settings → Shortcuts over the demo fleet:
/// `cargo test -p herder-gtk shortcuts_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-shortcuts/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn shortcuts_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("linux-shortcuts");
    let window = demo_window(&client);
    let shown = |name: &str| {
        window.act(name);
        settle(Duration::from_millis(3000));
        let mut dialogs: Vec<adw::Dialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        dialogs.pop().expect("the dialog")
    };
    let sheet = shown("win.cheat-sheet");
    capture(&sheet, &dir.join("cheat-sheet.png"));
    sheet.close();
    settle(Duration::from_millis(400));
    capture(&shown("win.settings"), &dir.join("settings-shortcuts.png"));
}

/// Two machines sharing their hub's skill library, an account's own skills, and a project that
/// checks one in.
pub fn skills_fleet() -> Vec<Machine> {
    let session = SessionHead {
        status: SessionStatus::Running,
        ..head("s-web", Some("github.com/acme/web"))
    };
    let mut devbox = machine("devbox", "devbox", vec![session]);
    let mut web = crate::lists::tests::project("github.com/acme/web", "web");
    web.remote = Some("git@github.com:acme/web.git".to_owned());
    devbox.projects = vec![web];
    devbox.accounts = vec![account(
        "claude-main",
        Provider::Claude,
        "Claude (work)",
        Vec::new(),
    )];
    devbox.skills = Some(
        serde_json::from_value(json!({
            "hub": true,
            "skills": [
                { "name": "deploy", "description": "Ship the web app to staging, then production",
                  "enabled": true, "providers": ["claude"] },
                { "name": "review-pr", "description": "Review a pull request for bugs and style",
                  "enabled": true, "providers": ["claude", "codex"] },
            ],
            "reload": [],
            "accounts": [{ "account_id": "claude-main", "skills": [
                { "name": "pdf", "description": "Read and fill PDF forms", "source": "account",
                  "path": "skills/pdf" },
            ]}],
        }))
        .expect("a skills status"),
    );
    devbox.session_skills.insert(
        SessionId::new("s-web"),
        vec![
            serde_json::from_value(json!({
                "name": "release-notes", "description": "Write the release notes from merged PRs",
                "source": "project", "path": ".claude/skills/release-notes",
            }))
            .expect("a skill"),
        ],
    );
    let mut laptop = machine("laptop", "laptop", Vec::new());
    laptop.skills = Some(
        serde_json::from_value(json!({
            "hub": true,
            "skills": [
                { "name": "deploy", "description": "Ship the web app to staging, then production",
                  "enabled": true, "providers": ["claude"] },
                { "name": "review-pr", "description": "Review a pull request for bugs and style",
                  "enabled": true, "providers": ["claude"] },
            ],
            "reload": [],
        }))
        .expect("a skills status"),
    );
    vec![devbox, laptop]
}

/// Skills over a made-up fleet, its sheets, and a project's settings:
/// `cargo test -p herder-gtk skills_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-skills/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn skills_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-skills");
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::new(|_, _| {
        Box::pin(async { Ok(herder_protocol::CommandResult::Applied) })
    }));
    window.show_machines(&skills_fleet());
    window.present();
    window.set_size(1440, 900);
    window.pick_for_test(crate::lists::Section::Skills);
    for row in window.skills().rows(crate::skills::Tab::Library) {
        if let Ok(row) = row.downcast::<adw::ExpanderRow>() {
            row.set_expanded(true);
        }
    }
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("skills.png"));
    let dialog = |shot: &str| {
        settle(Duration::from_millis(800));
        let mut dialogs: Vec<adw::Dialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        let dialog = dialogs.pop().expect("the dialog");
        capture(&dialog, &dir.join(shot));
        dialog.close();
        settle(Duration::from_millis(400));
    };
    let (import, new_skill) = window.skills().header_buttons();
    new_skill.emit_clicked();
    dialog("skill-editor.png");
    import.emit_clicked();
    dialog("skill-import.png");
    // Deleting a skill of the library; replacing one, then its confirmation.
    let action = |tooltip: &str| {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        for row in window.skills().rows(crate::skills::Tab::Library) {
            crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
        }
        buttons
            .into_iter()
            .find(|b| b.tooltip_text().as_deref() == Some(tooltip))
            .expect(tooltip)
            .emit_clicked();
    };
    action("Delete deploy");
    dialog("skill-delete.png");
    action("Replace deploy…");
    settle(Duration::from_millis(800));
    {
        let mut dialogs: Vec<adw::Dialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        let editor = dialogs.pop().expect("the editor");
        capture(&editor, &dir.join("skill-replace.png"));
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(editor.upcast_ref(), &mut buttons);
        buttons
            .into_iter()
            .find(|b| b.label().as_deref() == Some("Replace…"))
            .expect("Replace…")
            .emit_clicked();
        dialog("skill-replace-confirm.png");
        editor.close();
        // The closing editor leaves the tree only once its animation ends.
        settle(Duration::from_millis(1500));
    }
    window.pick_for_test(crate::lists::Section::Project(
        herder_protocol::ProjectId::new("github.com/acme/web"),
    ));
    window.open_project_settings_for_test();
    dialog("project-settings.png");

    // Long names in a narrow window: nothing may wrap into another column or push a control off.
    let mut long = skills_fleet();
    long[1].name = "build-box-in-the-basement-rack-two".to_owned();
    if let Some(status) = long[0].skills.as_mut() {
        status.skills.push(
            serde_json::from_value(json!({
                "name": "summarize-weekly-engineering-metrics-for-leadership",
                "description": "Collect the week's deploy, incident and review numbers into a \
                                one-page summary for the leadership sync",
                "enabled": true, "providers": ["claude", "codex"],
            }))
            .expect("a skill"),
        );
    }
    window.show_machines(&long);
    window.set_size(760, 900);
    window.pick_for_test(crate::lists::Section::Skills);
    for row in window.skills().rows(crate::skills::Tab::Library) {
        if let Ok(row) = row.downcast::<adw::ExpanderRow>() {
            row.set_expanded(true);
        }
    }
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("skills-long.png"));
}

/// `studio`, whose bots trash-can and acme-ops started conversations: one waits for the user.
fn bots_fleet() -> (Vec<Machine>, Vec<(SessionKey, SessionUpdate)>) {
    use crate::lists::tests::{approval, bot_head, key, update};
    use herder_protocol::BotPlace;
    let channel = |name: &str| BotPlace::Channel {
        name: name.to_owned(),
    };
    let titled = |head: SessionHead, title: &str| SessionHead {
        title: Some(title.to_owned()),
        ..head
    };
    let sessions = vec![
        titled(
            bot_head("b1", "acme-ops", "Sam", BotPlace::Direct),
            "Roll back the staging deploy",
        ),
        titled(
            bot_head("b2", "trash-can", "Kim", channel("general")),
            "Partial refunds in the refund policy",
        ),
        titled(
            bot_head("b3", "trash-can", "Alex", BotPlace::Direct),
            "Pricing page shows USD in the EU",
        ),
        titled(
            bot_head("b4", "trash-can", "Kim", channel("web")),
            "Why invoice exports time out",
        ),
    ];
    let mut studio = crate::lists::tests::machine("studio", "studio", sessions);
    studio.projects = vec![crate::lists::tests::project("p-api", "api")];
    let mut waiting = update("b1", vec![approval("a1", "Run kubectl rollout undo")]);
    for event in &mut waiting.events {
        event.at = Timestamp::from_second(Timestamp::now().as_second() - 25 * 60).expect("a time");
    }
    let updates = vec![(key("studio", "b1"), waiting)];
    (vec![studio], updates)
}

/// The bots the screenshots' `studio` runs, with trash-can's people and instructions.
fn screenshot_bots() -> Vec<herder_protocol::Bot> {
    let bot = |id: &str, allow: serde_json::Value, instructions: Option<&str>| {
        serde_json::from_value(serde_json::json!({
            "bot_id": id, "kind": "slack", "name": id,
            "token": format!("bot-{id}/BOT_TOKEN"), "app_token": format!("bot-{id}/APP_TOKEN"),
            "allow": allow, "instructions": instructions,
        }))
        .expect("a bot")
    };
    vec![
        bot(
            "trash-can",
            serde_json::json!([
                { "external_user_id": "U04SAM0001", "display_name": "Sam", "dm": true,
                  "channels": true, "approve": true, "notify": false, "owner": true },
                { "external_user_id": "U04KIM0003", "display_name": "Kim", "dm": true,
                  "channels": true },
                { "external_user_id": "U04ALEX002", "display_name": "Alex", "dm": true,
                  "channels": true, "approve": true },
            ]),
            Some(
                "Answer in British English, briefly.\nPayments questions go to the \
                 **payments** project; anything about deploys to **infra**.",
            ),
        ),
        bot("acme-ops", serde_json::json!([]), None),
        bot(
            "customer-support-escalations-bot",
            serde_json::json!([
                { "external_user_id": "U04ALEXANDRIA0001",
                  "display_name": "Alexandria Montgomery-Fitzgerald", "dm": true,
                  "channels": true, "approve": true, "owner": true },
                { "external_user_id": "U04BARTHOLOMEW002",
                  "display_name": "Bartholomew Okonkwo-Vasquez", "dm": true, "notify": true },
            ]),
            None,
        ),
    ]
}

/// A bot's page on a machine linked to a hub, in dark and light, where every message goes to
/// its sender's personal agent:
/// `cargo test -p herder-gtk bot_hub_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-bots/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn bot_hub_screenshots() {
    use herder_protocol::{CommandBody, CommandResult};
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-bots");
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::new(|_, command| {
        Box::pin(async move {
            Ok(match command {
                CommandBody::ListBots => CommandResult::Bots {
                    bots: screenshot_bots(),
                },
                CommandBody::GetHubLink => CommandResult::HubLink {
                    is_hub: false,
                    hub: Some(herder_protocol::LinkedHub {
                        address: "home.example.net:7447".to_owned(),
                        fingerprint: "ab12".to_owned(),
                        backup: true,
                        secrets: true,
                        cliproxyapi: None,
                    }),
                    volume: None,
                    local_hub: false,
                },
                CommandBody::GetBotMemory { bot_id } => CommandResult::BotMemory {
                    bot_id,
                    memory: serde_json::from_value(serde_json::json!({ "facts": [] }))
                        .expect("a memory"),
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    let (machines, _) = bots_fleet();
    window.show_machines(&machines);
    window.present();
    window.set_size(1440, 900);
    window.pick_for_test(crate::lists::Section::Integrations);
    settle(Duration::from_millis(800));
    window.open_bot(
        &herder_protocol::HostId::new("studio"),
        &herder_protocol::BotId::new("trash-can"),
    );
    let style = adw::StyleManager::default();
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        settle(Duration::from_millis(1200));
        capture(
            &window.root(),
            &dir.join(format!("bot-page-hub-{name}.png")),
        );
    }
}

#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn bots_screenshots() {
    use herder_protocol::{CommandBody, CommandResult};
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-bots");
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::new(|_, command| {
        Box::pin(async move {
            let ago = |minutes: i64| {
                Timestamp::from_second(Timestamp::now().as_second() - minutes * 60)
                    .expect("a time")
                    .to_string()
            };
            Ok(match command {
                CommandBody::ListBots => CommandResult::Bots {
                    bots: screenshot_bots(),
                },
                CommandBody::GetBotMemory { bot_id } => CommandResult::BotMemory {
                    bot_id,
                    memory: serde_json::from_value(serde_json::json!({ "facts": [
                        { "id": "f1", "text": "Staging deploys go through make deploy-staging",
                          "learned_at": ago(14), "by": "Ada",
                          "place": { "type": "channel", "name": "infra" },
                          "thread": { "kind": "slack", "bot_id": "trash-can", "channel_id": "C1",
                                      "thread_id": "1.2", "url": "https://acme.slack.com/archives/C1/p12" } },
                        { "id": "f2", "text": "Ada leads payments; refunds questions go to her",
                          "learned_at": ago(3 * 24 * 60), "by": "Sam",
                          "place": { "type": "direct" },
                          "thread": { "kind": "slack", "bot_id": "trash-can", "channel_id": "D1",
                                      "thread_id": "3.4", "url": "https://acme.slack.com/archives/D1/p34" } },
                        { "id": "f3", "text": "Release notes are written in the CHANGELOG, never in the PR body",
                          "learned_at": ago(8 * 24 * 60) },
                    ] }))
                    .expect("a memory"),
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    let (machines, updates) = bots_fleet();
    window.show_machines(&machines);
    for (key, update) in &updates {
        window.apply(key, update);
    }
    window.present();
    window.set_size(1440, 900);
    // Integrations lists the bots, which names them.
    window.pick_for_test(crate::lists::Section::Integrations);
    settle(Duration::from_millis(800));
    window.pick_for_test(crate::lists::Section::Bots(None));
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("bot-sessions.png"));

    let studio = herder_protocol::HostId::new("studio");
    window.pick_for_test(crate::lists::Section::Integrations);
    window.open_bot(&studio, &herder_protocol::BotId::new("trash-can"));
    settle(Duration::from_millis(800));
    let dialog = |row: &str, shot: &str| {
        window
            .integrations_rows()
            .iter()
            .find(|each| each.title() == row)
            .expect("the row")
            .emit_activate();
        settle(Duration::from_millis(1000));
        let mut dialogs: Vec<adw::Dialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        let dialog = dialogs
            .into_iter()
            .rfind(|dialog| dialog.is_mapped())
            .expect("the dialog");
        capture(&dialog, &dir.join(shot));
        dialog.close();
        settle(Duration::from_millis(400));
    };
    capture(&window.root(), &dir.join("bot-page.png"));
    dialog("Memory", "bot-knowledge.png");
    dialog("Kim", "bot-person.png");

    // Removing Kim asks first, naming the bot she is removed from.
    window
        .integrations_rows()
        .iter()
        .find(|each| each.title() == "Kim")
        .expect("Kim's row")
        .emit_activate();
    settle(Duration::from_millis(1000));
    let mut dialogs: Vec<adw::Dialog> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
    let sheet = dialogs
        .into_iter()
        .rfind(|dialog| dialog.is_mapped())
        .expect("Kim's sheet");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Remove…"))
        .expect("Remove…")
        .emit_clicked();
    settle(Duration::from_millis(1000));
    let mut dialogs: Vec<adw::Dialog> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
    let ask = dialogs
        .into_iter()
        .rfind(|dialog| dialog.is_mapped())
        .expect("the confirmation");
    capture(&ask, &dir.join("bot-remove-person.png"));
    ask.close();
    sheet.close();
    settle(Duration::from_millis(400));

    // Removing the bot can't be undone, so it says what is lost and asks for its name. Its
    // dialog opens on an entry, which broadway can't present, so it draws in its own window.
    let bot = screenshot_bots()
        .into_iter()
        .find(|bot| bot.bot_id.as_str() == "trash-can")
        .expect("trash-can");
    let dialog = gtk::Box::new(gtk::Orientation::Vertical, 0);
    dialog.add_css_class("ds-dialog");
    dialog.append(
        &crate::design::confirmation(&crate::integrations::bot_removal(&bot, "studio")).root,
    );
    let own = adw::Window::builder()
        .default_width(460)
        .content(&dialog)
        .build();
    own.present();
    settle(Duration::from_millis(1500));
    capture(&dialog, &dir.join("bot-remove.png"));
    own.close();

    // Long names on a phone-wide window: nothing may wrap under its neighbour or lose its end.
    let long = herder_protocol::BotId::new("customer-support-escalations-bot");
    window.set_size(420, 900);
    settle(Duration::from_millis(1200));
    // Picking the section, as a tap does, hides the collapsed sidebar.
    window.pick_for_test(crate::lists::Section::Integrations);
    window.open_bot(&studio, &long);
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("bot-page-long.png"));
    let bot = screenshot_bots()
        .into_iter()
        .find(|bot| bot.bot_id == long)
        .expect("the long-named bot");
    let dialog = gtk::Box::new(gtk::Orientation::Vertical, 0);
    dialog.add_css_class("ds-dialog");
    dialog.append(
        &crate::design::confirmation(&crate::integrations::bot_removal(
            &bot,
            "build-server-eu-west-2",
        ))
        .root,
    );
    let small = adw::Window::builder()
        .default_width(360)
        .content(&dialog)
        .build();
    small.present();
    settle(Duration::from_millis(1500));
    capture(&dialog, &dir.join("bot-remove-long.png"));
    small.close();
}

/// The Remote access page over the Mac's screenshot fleet, in dark and in light (`-light`):
/// Hub's row, the page, each way in that has controls opened, a machine's routes, the proxy
/// headers dialog, the confirmation that turns the hub's WireGuard off, and the page of a
/// fleet with nothing set up.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn remote_access_screenshots() {
    use herder_protocol::{CommandBody, CommandResult};
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-remote-access");
    for (scheme, suffix) in [
        (adw::ColorScheme::ForceDark, ""),
        (adw::ColorScheme::ForceLight, "-light"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        let shot = |window: &MainWindow, name: &str| {
            settle(Duration::from_millis(600));
            capture(&window.root(), &dir.join(format!("{name}{suffix}.png")));
        };
        // The demo fleet on a fresh window, at its Hub. Each open way gets one: broadway's
        // server fails when an open row with rows inside closes.
        // `long`: every machine with a long name, at a phone's width.
        let open = |long: bool| {
            let window = MainWindow::new(None);
            window.present();
            if long {
                window.set_size(460, 1000);
            } else {
                window.set_size(1200, 900);
            }
            window.set_sender(std::rc::Rc::new(|_, command| {
            Box::pin(async move {
                Ok(match command {
                    CommandBody::GetRemoteAccess => CommandResult::RemoteAccess {
                        remote_access: Box::new(
                            serde_json::from_value(json!({
                                "settings": {
                                    "wireguard": { "port": 51820, "endpoint": "home.example.net:51820" },
                                    "cloudflare": {
                                        "account_id": "0123456789abcdef", "api_token": "cloudflare/CLOUDFLARE_API_TOKEN",
                                        "relay": true, "tunnel_hostname": "hub.example.com",
                                    },
                                },
                                "wireguard": { "endpoint": "home.example.net:51820", "enrolled": true },
                                "tunnel": { "url": "wss://hub.example.com", "state": "up" },
                                "relay": { "url": "", "state": "failed", "error": "the token lacks Workers Scripts edit" },
                            }))
                            .expect("remote access"),
                        ),
                    },
                    other => crate::view_tests::remote_answers(&other)?,
                })
            })
        }));
            window.set_ops(std::rc::Rc::new(crate::view_tests::RemoteOps(
                std::rc::Rc::default(),
            )));
            let mut fleet = crate::view_tests::remote_fleet();
            if let Some(hub) = fleet.iter_mut().find(|m| m.name == "herder-hub-0") {
                hub.front_doors = vec![herder_client_core::FrontDoor {
                    address: "wss://hub.example.com".to_owned(),
                    expires_at: Some("2026-12-31T00:00:00Z".parse().expect("a time")),
                    sign_in: false,
                }];
            }
            if long {
                for machine in &mut fleet {
                    machine.name = format!("{}-in-the-basement-rack-cabinet", machine.name);
                }
            }
            window.show_machines(&fleet);
            window.pick_for_test(crate::lists::Section::Hub);
            settle(Duration::from_millis(1500));
            window.flush();
            window
        };
        let to_page = |window: &MainWindow| {
            window
                .hub_rows()
                .into_iter()
                .find(|row| row.has_css_class("remote-card"))
                .expect("the remote access row")
                .emit_activate();
            settle(Duration::from_millis(800));
        };
        let window = open(false);
        shot(&window, "hub");
        to_page(&window);
        shot(&window, "page");
        let machine = window
            .hub_rows()
            .into_iter()
            .find_map(|row| {
                row.downcast::<adw::ExpanderRow>()
                    .ok()
                    .filter(|row| row.has_css_class("machine-routes"))
            })
            .expect("a machine's routes");
        machine.set_expanded(true);
        shot(&window, "machine");
        window.root().close();
        for way in ["own-vpn", "hub-wireguard", "cloudflare", "public-address"] {
            let page = open(false);
            to_page(&page);
            let mut rows: Vec<adw::ExpanderRow> = Vec::new();
            crate::window::find_all_for_test(page.root().upcast_ref(), &mut rows);
            let row = rows
                .into_iter()
                .find(|row| row.widget_name() == way)
                .expect("the way in");
            row.set_expanded(true);
            // The ways in, on the page's canvas, this one open.
            let group = row
                .ancestor(adw::PreferencesGroup::static_type())
                .expect("the ways in");
            group.add_css_class("background");
            settle(Duration::from_millis(1500));
            capture(&group, &dir.join(format!("way-{way}{suffix}.png")));
            page.root().close();
        }
        // The proxy headers dialog's content in a window of its own: broadway's server
        // fails presenting a dialog over the full page.
        let dialog = crate::remote_page::address_headers_dialog(
            std::rc::Rc::new(crate::view_tests::RemoteOps(std::rc::Rc::default())),
            &herder_protocol::HostId::new("herder-hub-0"),
            "wss://hub.example.com",
            &[
                "cf-access-client-id".to_owned(),
                "cf-access-client-secret".to_owned(),
            ],
        );
        let content = dialog.child().expect("the dialog's content");
        dialog.set_child(None::<&gtk::Widget>);
        let frame = adw::Window::builder()
            .default_width(480)
            .content(&content)
            .build();
        frame.present();
        settle(Duration::from_millis(600));
        capture(&frame, &dir.join(format!("address-headers{suffix}.png")));
        frame.close();

        // The confirmation Turn Off… asks, drawn in a window of its own: broadway's server
        // fails drawing a dialog that opens on an input.
        let options = crate::remote::Options {
            hub_wireguard: Some("home.example.net:51820".to_owned()),
            ..Default::default()
        };
        let confirmation =
            crate::design::confirmation(&crate::remote_page::turning_off(&options, "herder-hub-0"));
        let frame = adw::Window::builder()
            .default_width(480)
            .content(&confirmation.root)
            .build();
        frame.present();
        settle(Duration::from_millis(600));
        capture(&frame, &dir.join(format!("turn-off-wireguard{suffix}.png")));
        frame.close();
        // A fleet with no hub and nothing set up: the one thing to do leads the page.
        let mut home = crate::lists::tests::machine("studio", "studio", Vec::new());
        home.address = Some("192.168.1.5:7447".to_owned());
        home.addresses = vec!["192.168.1.5:7447".to_owned()];
        let none = MainWindow::new(None);
        none.present();
        none.set_size(1200, 900);
        none.show_machines(&[home]);
        none.pick_for_test(crate::lists::Section::Hub);
        settle(Duration::from_millis(800));
        none.hub_rows()
            .into_iter()
            .find(|row| row.has_css_class("remote-card"))
            .expect("the remote access row")
            .emit_activate();
        shot(&none, "none");
        none.root().close();
        // Long names at a phone's width, a way open: names cut on one line, nothing off the side.
        for way in ["own-vpn", "hub-wireguard"] {
            let page = open(true);
            to_page(&page);
            let mut rows: Vec<adw::ExpanderRow> = Vec::new();
            crate::window::find_all_for_test(page.root().upcast_ref(), &mut rows);
            let row = rows
                .into_iter()
                .find(|row| row.widget_name() == way)
                .expect("the way in");
            row.set_expanded(true);
            if way == "own-vpn" {
                shot(&page, "long-page");
            }
            let group = row
                .ancestor(adw::PreferencesGroup::static_type())
                .expect("the ways in");
            group.add_css_class("background");
            settle(Duration::from_millis(1500));
            capture(&group, &dir.join(format!("long-{way}{suffix}.png")));
            page.root().close();
        }
    }
}

/// An agent's `request_secret` and `store_secret` cards, as the Mac's request-secret
/// screenshots show them: `cargo test -p herder-gtk secret_screenshots -- --ignored` writes
/// them to `docs/screenshots/linux-secrets/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn secret_screenshots() {
    let dir = out_dir("linux-secrets");
    for (request, name) in [(true, "request-secret"), (false, "store-secret")] {
        let (window, _) = crate::view_tests::secret_asked(request);
        crate::theme::load();
        if let Some(settings) = gtk::Settings::default() {
            settings.set_gtk_enable_animations(false);
        }
        window.present();
        window.set_size(1100, 900);
        settle(Duration::from_millis(1500));
        let card = window
            .session_view()
            .request_card()
            .expect("the secret's card");
        capture(&card, &dir.join(format!("{name}.png")));
        capture(&window.root(), &dir.join(format!("{name}-window.png")));
    }
}

/// The api session's extras: the queue over the composer, find, the checkpoint rail, the
/// children card, a usage limit's card and the inspector:
/// `cargo test -p herder-gtk session_extras_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-session-extras/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn session_extras_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    // Dark, as the app draws; `HERDER_SCREENSHOT_SCHEME=light` draws them light instead.
    if std::env::var("HERDER_SCREENSHOT_SCHEME").as_deref() == Ok("light") {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceLight);
    }
    let dir = out_dir("linux-session-extras");
    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: herder_protocol::SessionId::new("s-api"),
    };
    let shot = |moment_name: &str,
                fleet: &dyn Fn(&mut Vec<Machine>),
                act: &dyn Fn(&MainWindow),
                file: &str| {
        let window = MainWindow::new(None);
        window.set_sender(std::rc::Rc::new(|_, _| {
            Box::pin(async { Ok(herder_protocol::CommandResult::Applied) })
        }));
        let (status, update) = moment(moment_name);
        let mut machines = machines(status);
        fleet(&mut machines);
        window.show_machines(&machines);
        window.apply(&key, &update);
        window.open(&key);
        window.present();
        window.set_size(
            if file.starts_with("inspector") {
                1440
            } else {
                1100
            },
            760,
        );
        settle(Duration::from_millis(800));
        act(&window);
        settle(Duration::from_millis(600));
        window.session_view().scroll_to_end();
        settle(Duration::from_millis(1200));
        // A card alone, as the Mac's shots of one frame it.
        match window
            .session_view()
            .transcript_widget(file.trim_end_matches(".png"))
        {
            Some(card) if file == "failure-card.png" => capture(&card, &dir.join(file)),
            _ => capture(&window.root(), &dir.join(file)),
        }
        window.root().close();
    };
    let queued = |id: &str, text: &str, agent: bool| -> herder_protocol::QueuedPrompt {
        serde_json::from_value(json!({
            "prompt_id": id, "text": text, "images": if id == "q1" { 1 } else { 0 }, "files": 0,
            "by": "dev",
            "agent_message": agent.then(|| json!({
                "sender_session_id": "s-docs", "message_id": "m1", "hop_count": 1,
                "permission_ceiling": "ask",
            })),
        }))
        .expect("a queued prompt")
    };
    shot(
        "chat",
        &|machines| {
            machines[0].sessions[0].queue = vec![
                queued("q1", "Then add a metrics endpoint next to it", false),
                queued("q2", "The docs site says the port is 8080, not 3000", true),
                queued("q3", "And note both in the changelog", false),
            ];
        },
        &|window| window.session_view().queue_tray().hover_all(),
        "queue-tray.png",
    );
    shot(
        "chat",
        &|_| {},
        &|window| {
            let view = window.session_view();
            view.activate("find");
            view.find_bar().type_query("router");
        },
        "find.png",
    );
    shot(
        "switched",
        &|_| {},
        &|window| {
            window.session_view().checkpoint_rail().hover_at(0);
        },
        "checkpoints.png",
    );
    shot("chat", &|_| {}, &|_| {}, "children-card.png");
    shot("failed", &|_| {}, &|_| {}, "failure-card.png");
    shot(
        "failed",
        &|_| {},
        &|window| {
            window.session_view().open_inspector();
        },
        "inspector-events.png",
    );
    shot(
        "failed",
        &|_| {},
        &|window| {
            window.session_view().open_inspector().pick("stats");
        },
        "inspector-stats.png",
    );
}

/// The api session after five reports from four of its agents, while the fifth waits on the
/// user: `cargo test -p herder-gtk child_reports_screenshots -- --ignored` writes the window,
/// and its inspector on the agents, to `docs/screenshots/linux-child-reports/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn child_reports_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-child-reports");
    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: SessionId::new("s-api"),
    };
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::new(|_, _| {
        Box::pin(async { Ok(herder_protocol::CommandResult::Applied) })
    }));
    let (_, update) = moment("reports");
    window.show_machines(&reports_fleet(SessionStatus::NeedsYou));
    window.apply(&key, &update);
    window.open(&key);
    window.present();
    window.set_size(1000, 740);
    settle(Duration::from_millis(800));
    // The whole transcript, past the window's height: the reports are at its end.
    let shot = std::env::var("HERDER_SHOT").unwrap_or_default();
    // Its window's ground behind it, which the window draws, not the transcript.
    window
        .session_view()
        .transcript_box()
        .add_css_class("background");
    settle(Duration::from_millis(300));
    capture(
        window.session_view().transcript_box(),
        &dir.join(format!("transcript-{shot}.png")),
    );
    if shot == "after" {
        window
            .session_view()
            .transcript_button("Read the reports")
            .emit_clicked();
        settle(Duration::from_millis(1200));
        capture(&window.root(), &dir.join("inspector-agents.png"));
    }
    window.root().close();
}

/// The api session's artifacts and sub-agents, and the viewer and page they open:
/// `cargo test -p herder-gtk artifacts_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-artifacts/`.
#[test]
#[ignore = "writes screenshots; run on demand"]
fn artifacts_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-artifacts");
    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: herder_protocol::SessionId::new("s-api"),
    };
    let shot = |moment_name: &str, act: &dyn Fn(&MainWindow), file: &str| {
        let window = MainWindow::new(None);
        window.set_sender(std::rc::Rc::new(|_, command| {
            let reply = match &command {
                herder_protocol::CommandBody::GetAttachment { attachment_id, .. } => {
                    artifact_data(attachment_id)
                }
                _ => Ok(herder_protocol::CommandResult::Applied),
            };
            Box::pin(async move { reply })
        }));
        let (status, update) = moment(moment_name);
        window.show_machines(&machines(status));
        window.apply(&key, &update);
        window.open(&key);
        window.present();
        window.set_size(1100, 760);
        settle(Duration::from_millis(800));
        window.session_view().scroll_to_end();
        settle(Duration::from_millis(600));
        act(&window);
        settle(Duration::from_millis(1200));
        // Snapshots draw neither the scroll position nor dialogs: a card or a dialog alone.
        let view = window.session_view();
        let widget: gtk::Widget = if let Some(viewer) = view.viewer() {
            viewer.dialog().clone().upcast()
        } else if let Some(page) = view.agent_page() {
            page.dialog().clone().upcast()
        } else if file.starts_with("agent") {
            view.transcript_column()
        } else {
            view.transcript_widget("artifact-card").expect("a card")
        };
        capture(&widget, &dir.join(file));
        window.root().close();
    };
    shot("artifacts", &|_| {}, "artifact-card.png");
    shot(
        "artifacts",
        &|window| {
            window
                .session_view()
                .open_artifact(AttachmentId::new(ARTIFACT_SHOT));
        },
        "viewer-image.png",
    );
    shot(
        "artifacts",
        &|window| {
            window
                .session_view()
                .open_artifact(AttachmentId::new(ARTIFACT_LOG));
        },
        "viewer-text.png",
    );
    shot("subagents", &|_| {}, "agent-cards.png");
    shot(
        "subagents",
        &|window| {
            window.session_view().open_agent(ItemId::new("ag1"));
        },
        "native-agent.png",
    );
    shot(
        "subagents",
        &|window| {
            window.session_view().open_agent(ItemId::new("ag2"));
        },
        "native-agent-running.png",
    );
}

/// The Board's extras over the demo fleet: the demo's band, the sort menu, the stalled-work
/// line, the acts-for banner and the launch splash:
/// `cargo test -p herder-gtk extras_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-extras/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn extras_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("linux-extras");
    let window = demo_window(&client);
    window.set_demo();
    settle(Duration::from_millis(600));
    capture(&window.root(), &dir.join("demo-banner.png"));

    // devbox asleep with work open on it.
    let mut machines = client.machines();
    if let Some(devbox) = machines.iter_mut().find(|m| m.name == "devbox") {
        devbox.connection = herder_client_core::ConnectionState::Disconnected {
            error: "timed out".to_owned(),
        };
    }
    window.show_machines(&machines);
    window.flush();
    settle(Duration::from_millis(600));
    capture(&window.root(), &dir.join("stalled-work.png"));

    window.open_sort_menu();
    settle(Duration::from_millis(600));
    capture(&window.sort_popover(), &dir.join("sort-menu.png"));

    let acted = crate::view_tests::acted_for(&["alice"]);
    acted.present();
    acted.set_size(1100, 700);
    settle(Duration::from_millis(1200));
    capture(&acted.root(), &dir.join("acts-for.png"));

    let splash = MainWindow::new(None);
    splash.present();
    splash.set_size(1100, 700);
    splash.show_splash();
    settle(Duration::from_millis(1350));
    capture(&splash.root(), &dir.join("splash.png"));
}

/// Starting a session over the demo fleet: New Session's palette and its Add project form with
/// the folder browser, a project's draft, and the `$` skills over a session's prompt:
/// `cargo test -p herder-gtk start_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-start/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn start_screenshots() {
    use herder_protocol::{CommandBody, CommandResult, DirectoryEntry, SessionSkill, SkillSource};
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-start");
    let sender: crate::session_view::Sender = std::rc::Rc::new(|_, command| {
        Box::pin(async move {
            Ok(match command {
                CommandBody::ListDirectory { .. } => CommandResult::Directory {
                    path: "/home/dev/Projects".to_owned(),
                    entries: [
                        ("app", true),
                        ("site", true),
                        ("api-gateway", true),
                        ("Archive", false),
                        ("experiments", false),
                        ("notes", false),
                    ]
                    .into_iter()
                    .map(|(name, is_repo)| DirectoryEntry {
                        name: name.to_owned(),
                        is_dir: true,
                        is_repo,
                    })
                    .collect(),
                },
                _ => CommandResult::Applied,
            })
        })
    });
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::clone(&sender));
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0].projects = vec![
        crate::lists::tests::project("p-app", "app"),
        crate::lists::tests::project("p-site", "site"),
    ];
    let skill = |name: &str, description: &str| SessionSkill {
        name: name.to_owned(),
        description: description.to_owned(),
        source: SkillSource::Library,
        path: None,
    };
    fleet[0].session_skills.insert(
        herder_protocol::SessionId::new("s-api"),
        vec![
            skill("review-pr", "Review a pull request for bugs and style"),
            skill("release", "Cut a release: changelog, tag and publish"),
            skill("refactor", "Restructure code without changing behaviour"),
        ],
    );
    window.show_machines(&fleet);
    window.present();
    window.set_size(1100, 720);

    let dialog = crate::new_session::dialog(
        &window.root(),
        &fleet,
        Some(std::rc::Rc::clone(&sender)),
        std::rc::Rc::new(|_| {}),
    );
    settle(Duration::from_millis(2500));
    capture(&window.root(), &dir.join("new-session.png"));
    if let Some(stack) = dialog.child().and_downcast::<gtk::Stack>() {
        stack.set_visible_child_name("add");
    }
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("add-project.png"));
    dialog.force_close();

    window.open_draft(crate::draft::Draft {
        host_id: herder_protocol::HostId::new("h1"),
        project_id: Some(herder_protocol::ProjectId::new("p-app")),
    });
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("draft.png"));

    let key = SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: herder_protocol::SessionId::new("s-api"),
    };
    let (_, update) = moment("chat");
    window.apply(&key, &update);
    window.open(&key);
    window.session_view().type_prompt("Before merging, run $re");
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("skill-picker.png"));
}

/// Best machine in a project's draft (P39.2): the machine menu offering it, then a request
/// waiting with why: `cargo test -p herder-gtk best_machine_screenshots -- --ignored` writes
/// them to `docs/screenshots/p39-2/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn best_machine_screenshots() {
    use herder_protocol::{
        CommandBody, CommandResult, FleetHost, HostId, PersonId, Placement, PlacementId,
        PlacementState, ProjectId, WaitReason,
    };
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("p39-2");
    let sender: crate::session_view::Sender = std::rc::Rc::new(|_, command| {
        Box::pin(async move {
            Ok(match command {
                CommandBody::PlaceSession { spec } => CommandResult::Placement {
                    placement: Placement {
                        placement_id: PlacementId::new("pl1"),
                        person_id: PersonId::new("p1"),
                        project_id: spec.project_id,
                        provider: spec.provider,
                        needs: Vec::new(),
                        requested_at: Timestamp::now(),
                        state: PlacementState::Waiting {
                            reason: WaitReason::NotCloned,
                            message: "no online machine has app cloned".into(),
                        },
                    },
                },
                _ => CommandResult::Applied,
            })
        })
    });
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::clone(&sender));
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0].projects = vec![crate::lists::tests::project("p-app", "app")];
    let mut hub = machine("hub", "hub", Vec::new());
    hub.hosts = vec![FleetHost {
        addresses: Vec::new(),
        fingerprint: None,
        host_id: HostId::new("h1"),
        host_name: "box".into(),
        online: true,
        last_seen: Timestamp::now(),
        usage: None,
        relay: false,
    }];
    fleet.push(hub);
    window.show_machines(&fleet);
    window.present();
    window.set_size(1400, 720);
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: Some(ProjectId::new("p-app")),
    });
    let page = window.draft_page();
    page.pick_best();
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("linux-best-machine-draft.png"));
    if let Some(menu) = page.open_machine_menu() {
        settle(Duration::from_millis(1000));
        capture(&menu, &dir.join("linux-best-machine-menu.png"));
        menu.popdown();
    }
    page.start_with("Add a health endpoint to the API");
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("linux-best-machine-waiting.png"));
}

/// 24/7 machines and the Personal agent integration (P39.14): a project's draft on Best machine
/// by default with its machine menu, Hub work's 24/7 switch on a machine's page, the Personal
/// agent's row and page with its 24/7 machines, and Scheduled jobs' page listing them:
/// `cargo test -p herder-gtk always_on_screenshots -- --ignored` writes them to
/// `docs/screenshots/p39-14/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn always_on_screenshots() {
    use herder_protocol::{
        CommandBody, CommandResult, HostId, HubWorkSettings, PersonalAgent, ProjectId,
    };
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("p39-14");
    let enabled = std::rc::Rc::new(std::cell::Cell::new(false));
    let on = std::rc::Rc::clone(&enabled);
    let sender: crate::session_view::Sender = std::rc::Rc::new(move |host_id, command| {
        if let CommandBody::SetPersonalAgentEnabled { enabled } = command {
            on.set(enabled);
        }
        let enabled = on.get();
        let answer = match command {
            CommandBody::GetPersonalAgent
            | CommandBody::SetPersonalAgentEnabled { .. }
            | CommandBody::SetPersonalAgentDefaults { .. } => CommandResult::PersonalAgent {
                agent: PersonalAgent {
                    enabled,
                    name: "Juniper".into(),
                    named: true,
                    default_name: "Collie".into(),
                    prompt: "Merge once CI is green. Ask me before anything touches billing."
                        .into(),
                    session: None,
                    waiting: (!enabled).then(|| {
                        "the personal agent is off on this hub: an owner turns it on in the \
                         herder app, under Integrations"
                            .into()
                    }),
                },
            },
            CommandBody::GetHubWork | CommandBody::SetHubWork { .. } => CommandResult::HubWork {
                settings: HubWorkSettings {
                    max_permission: PermissionMode::AutoEdit,
                    always_on: host_id.as_str() == "h1",
                },
            },
            CommandBody::GetScheduledJobs => CommandResult::ScheduledJobs {
                integration: crate::jobs::fixtures::integration(true),
            },
            other => match crate::jobs::fixtures::answer(&other) {
                Some(answer) => answer,
                None => CommandResult::Applied,
            },
        };
        Box::pin(async move { Ok(answer) })
    });
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::clone(&sender));
    let (mut fleet, updates) = agent_fleet();
    fleet[0].projects = vec![crate::lists::tests::project("p-app", "app")];
    window.show_machines(&fleet);
    for (key, update) in &updates {
        window.apply(key, update);
    }
    window.present();
    window.set_size(1400, 760);

    // A project's draft is on Best machine with nothing picked.
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: Some(ProjectId::new("p-app")),
    });
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("linux-best-machine-default.png"));
    let page = window.draft_page();
    if let Some(menu) = page.open_machine_menu() {
        settle(Duration::from_millis(1000));
        capture(&menu, &dir.join("linux-best-machine-menu.png"));
        menu.popdown();
    }

    // Hub work on box's page: 24/7, next to the cap.
    window.pick_for_test(crate::lists::Section::Hub);
    window.open_machine(&HostId::new("h1"));
    settle(Duration::from_millis(1500));
    let mut rows: Vec<adw::SwitchRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut rows);
    if let Some(row) = rows.iter().find(|row| row.title() == "24/7") {
        row.grab_focus();
        settle(Duration::from_millis(800));
        capture(&window.root(), &dir.join("linux-machine-hub-work.png"));
    }

    // Integrations with the Personal agent's row, off; its page, then turned on.
    window.pick_for_test(crate::lists::Section::Integrations);
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("linux-integrations.png"));
    window.open_personal_agent_for_test();
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("linux-personal-agent-off.png"));
    let mut switches: Vec<adw::SwitchRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut switches);
    if let Some(switch) = switches.iter().find(|row| row.title() == "Personal agent") {
        switch.set_active(true);
    }
    settle(Duration::from_millis(1200));
    capture(&window.root(), &dir.join("linux-personal-agent-on.png"));

    // Scheduled jobs lists the 24/7 machines it runs on.
    window.open_jobs_for_test(&HostId::new("hub"));
    settle(Duration::from_millis(1500));
    let mut scrolled: Vec<gtk::ScrolledWindow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut scrolled);
    for scrolled in &scrolled {
        let adjustment = scrolled.vadjustment();
        adjustment.set_value(adjustment.upper());
    }
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("linux-jobs-247-machines.png"));
}

/// What removing asks, as `DestructiveConfirmation` does on the Mac: a machine's Claude login
/// on box beside the hub's login with the same email, removing the machine's own, and deleting
/// a skill, which asks for its name: `cargo test -p herder-gtk destructive_screenshots --
/// --ignored` writes them to `docs/screenshots/ds-2/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn destructive_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("ds-2");
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::new(|_, _| {
        Box::pin(async { Ok(herder_protocol::CommandResult::Applied) })
    }));
    let mut fleet = machines(SessionStatus::Idle);
    let email = "sam.security@example.com";
    fleet[0].accounts[0].email = Some(email.to_owned());
    let mut hub = fleet[0].accounts[0].clone();
    hub.account_id = AccountId::new("vault-security");
    hub.label = "Sam Security".to_owned();
    hub.hub_login = Some(format!("claude-{email}.json"));
    fleet[0].accounts.push(hub);
    window.show_machines(&fleet);
    window.present();
    window.set_size(1100, 800);
    window.pick_for_test(crate::lists::Section::Hub);
    window.open_machine(&herder_protocol::HostId::new("h1"));
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("linux-machine-accounts.png"));
    let dialog = |shot: &str| {
        settle(Duration::from_millis(800));
        let mut dialogs: Vec<adw::Dialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        let dialog = dialogs.pop().expect("the dialog");
        capture(&dialog, &dir.join(shot));
        dialog.close();
        settle(Duration::from_millis(400));
    };
    window.machines_buttons("Remove account…")[0].emit_clicked();
    dialog("linux-remove-machine-login.png");

    window.show_machines(&skills_fleet());
    window.pick_for_test(crate::lists::Section::Skills);
    settle(Duration::from_millis(800));
    let mut buttons: Vec<gtk::Button> = Vec::new();
    for row in window.skills().rows(crate::skills::Tab::Library) {
        crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
    }
    buttons
        .iter()
        .find(|b| b.tooltip_text().as_deref() == Some("Delete deploy"))
        .expect("Delete deploy")
        .emit_clicked();
    settle(Duration::from_millis(400));
    let mut entries: Vec<gtk::Entry> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut entries);
    if let Some(entry) = entries.last() {
        entry.set_text("depl");
    }
    dialog("linux-delete-skill-typed.png");
}

/// The design system's gallery, in dark and light:
/// `cargo test -p herder-gtk design_gallery_screenshots -- --ignored` writes them to
/// `docs/screenshots/ds-1/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn design_gallery_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("ds-1");
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        for (screen, widget, width, height) in crate::design::screens(false) {
            let window = adw::Window::builder()
                .default_width(width)
                .default_height(height)
                .content(&widget)
                .build();
            window.present();
            settle(Duration::from_millis(1500));
            capture(&widget, &dir.join(format!("linux-{screen}-{name}.png")));
            window.close();
        }
    }
}

/// A failed call's toast over the window, as the client's terse error said it and as
/// `app::describe` says it now (the app is dark only):
/// `cargo test -p herder-gtk error_toast_screenshots -- --ignored` writes them to
/// `docs/screenshots/ds-12/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn error_toast_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("ds-12");
    let error = || herder_client_core::Error::Unreachable {
        message: "connection refused".into(),
    };
    for (name, text) in [
        ("error-toast-before.png", error().to_string()),
        ("error-toast-after.png", crate::app::describe(error())),
    ] {
        let window = demo_window(&client);
        window.toast(&text);
        settle(Duration::from_millis(800));
        capture(&window.root(), &dir.join(name));
        window.root().close();
    }
}

/// Unlinking a machine from its hub, as the machine page asks it, dark and light:
/// `cargo test -p herder-gtk unlink_screenshots -- --ignored` writes them to
/// `docs/screenshots/ds-15/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn unlink_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("ds-15");
    let linked = herder_protocol::LinkedHub {
        address: "10.0.0.9:7447".to_owned(),
        fingerprint: "ab12cd34".to_owned(),
        backup: true,
        secrets: true,
        cliproxyapi: None,
    };
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        adw::StyleManager::default().set_color_scheme(scheme);
        let action = crate::machine_page::unlinking("devbox", &linked, Some("home-hub"));
        let view = crate::design::confirmation(&action);
        let (_, height, _, _) = view.root.measure(gtk::Orientation::Vertical, 480);
        let window = adw::Window::builder()
            .default_width(480)
            .default_height(height)
            .content(&view.root)
            .build();
        window.present();
        settle(Duration::from_millis(1000));
        capture(&window, &dir.join(format!("linux-unlink-{name}.png")));
        window.close();
    }
}

#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn hub_sections_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-hub-sections");
    let window = MainWindow::new(None);
    window.present();
    window.set_size(1440, 900);
    window.set_sender(std::rc::Rc::new(|host_id, command| {
        Box::pin(async move { crate::view_tests::hub_answers(&host_id, &command) })
    }));
    window.set_ops(std::rc::Rc::new(crate::view_tests::RemoteOps(
        std::rc::Rc::default(),
    )));
    window.show_machines(&crate::view_tests::hub_fleet());
    window.pick_for_test(crate::lists::Section::Hub);
    settle(Duration::from_millis(1500));
    window.flush();
    settle(Duration::from_millis(500));
    capture(&window.root(), &dir.join("hub.png"));
    if window.hub_scroll_to(700.0) {
        settle(Duration::from_millis(600));
        capture(&window.root(), &dir.join("hub-2.png"));
        window.hub_scroll_to(0.0);
    }

    window
        .hub_rows()
        .into_iter()
        .find(|row| row.title() == "herder-hub-0")
        .expect("the hub's row")
        .emit_activate();
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("hub-page.png"));
    let mut toggles: Vec<gtk::ToggleButton> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut toggles);
    toggles
        .into_iter()
        .find(|button| button.label().as_deref() == Some("Secrets"))
        .expect("the Secrets tab")
        .set_active(true);
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("hub-secrets.png"));
    if window.hub_scroll_to(700.0) {
        settle(Duration::from_millis(600));
        capture(&window.root(), &dir.join("hub-secrets-2.png"));
    }
}

/// Hub's Add, open, and A device of yours with its code:
/// `cargo test -p herder-gtk add_device_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-add-device/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn add_device_screenshots() {
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-add-device");
    let window = MainWindow::new(None);
    window.present();
    window.set_size(1100, 800);
    window.set_sender(std::rc::Rc::new(|host_id, command| {
        Box::pin(async move { crate::view_tests::hub_answers(&host_id, &command) })
    }));
    window.set_ops(std::rc::Rc::new(crate::view_tests::RemoteOps(
        std::rc::Rc::default(),
    )));
    window.show_machines(&crate::view_tests::hub_fleet());
    window.pick_for_test(crate::lists::Section::Hub);
    settle(Duration::from_millis(1500));
    let mut menus: Vec<gtk::MenuButton> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut menus);
    let add = menus
        .into_iter()
        .find(|menu| menu.tooltip_text().as_deref() == Some("Add a device of yours or a machine"))
        .expect("Hub's Add");
    add.popup();
    settle(Duration::from_millis(800));
    capture(&add.popover().expect("Add's menu"), &dir.join("add.png"));
    add.popdown();
    let mut rows: Vec<adw::ActionRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut rows);
    rows.into_iter()
        .find(|row| row.title() == "A device of yours")
        .expect("A device of yours")
        .emit_activate();
    settle(Duration::from_millis(1000));
    let mut dialogs: Vec<adw::Dialog> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
    capture(
        &dialogs.pop().expect("A device of yours"),
        &dir.join("add-device.png"),
    );
}

/// Add a machine with a fleet link that carries the hub's sign-in pass, before signing in and
/// waiting for the code's approval:
/// `cargo test -p herder-gtk join_with_pass_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-join-with-pass/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn join_with_pass_screenshots() {
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-join-with-pass");
    let (window, _) = crate::view_tests::joining_with_pass();
    window.set_size(1100, 760);
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("waiting-for-approval.png"));
}

/// Hub's Needs you for an owner whose machines work only at home, and its guided setup of
/// herder's VPN: the card, the three steps with an address typed, an address behind CGNAT,
/// and the VPN on.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn remote_setup_screenshots() {
    use herder_protocol::{CommandBody, CommandResult};
    use std::cell::RefCell;
    use std::rc::Rc;
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    let dir = out_dir("p27-offer-remote-access");
    let window = MainWindow::new(None);
    window.present();
    window.set_size(1200, 900);
    let on: Rc<RefCell<Option<serde_json::Value>>> = Rc::default();
    window.set_sender(Rc::new(move |_, command: CommandBody| {
        if let CommandBody::SetRemoteAccess { settings } = &command {
            *on.borrow_mut() = Some(json!({
                "settings": settings,
                "wireguard": { "endpoint": "203.0.113.7:51900", "enrolled": true },
            }));
        }
        let offer = on.borrow().clone().unwrap_or_else(|| json!({}));
        Box::pin(async move {
            Ok(match command {
                CommandBody::GetRemoteAccess | CommandBody::SetRemoteAccess { .. } => {
                    CommandResult::RemoteAccess {
                        remote_access: serde_json::from_value(offer).expect("remote access"),
                    }
                }
                other => crate::view_tests::remote_answers(&other)?,
            })
        })
    }));
    window.set_ops(Rc::new(crate::view_tests::FakeOps(
        Rc::default(),
        Rc::default(),
    )));
    // At home: the hub at its home address, the rest through it, Tailscale listed and silent.
    let mut fleet = crate::view_tests::remote_fleet();
    for machine in &mut fleet {
        if machine.name == "herder-hub-0" {
            machine.addresses = vec!["172.20.40.200:7448".to_owned()];
            machine.address = Some("172.20.40.200:7448".to_owned());
            machine.address_headers.clear();
        } else {
            let hub = "hub://herder-hub-0".to_owned();
            if !machine.addresses.contains(&hub) {
                machine.addresses.push(hub.clone());
            }
            machine.address = Some(hub);
        }
    }
    window.show_machines(&fleet);
    window.pick_for_test(crate::lists::Section::Hub);
    settle(Duration::from_millis(1500));
    let shot = |name: &str| {
        settle(Duration::from_millis(600));
        capture(&window.root(), &dir.join(format!("linux-{name}.png")));
    };
    shot("hub");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Or run herder’s own VPN on the hub…"))
        .expect("herder’s own VPN")
        .emit_clicked();
    settle(Duration::from_millis(300));
    let mut entries: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut entries);
    let address = entries.last().expect("the address").clone();
    address.set_text("100.72.1.9");
    shot("setup-cgnat");
    address.set_text("203.0.113.7");
    shot("setup");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Turn on"))
        .expect("Turn on")
        .emit_clicked();
    settle(Duration::from_millis(500));
    shot("setup-on");
}

/// A hub's Scheduled jobs from Integrations: its row, the list of hubs, the setup while it is
/// off, its jobs and machines as its owner and as a member sees them, a job's page with its run
/// history, and the New job sheet:
/// `cargo test -p herder-gtk jobs_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-jobs/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn jobs_screenshots() {
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-jobs");
    let style = adw::StyleManager::default();
    let hub = herder_protocol::HostId::new("home-hub");
    {
        let (window, _) = crate::view_tests::jobs_window_with(false);
        window.set_size(1280, 860);
        settle(Duration::from_millis(800));
        for (scheme, name) in [
            (adw::ColorScheme::ForceDark, "dark"),
            (adw::ColorScheme::ForceLight, "light"),
        ] {
            style.set_color_scheme(scheme);
            window.integrations_pop_for_test();
            settle(Duration::from_millis(800));
            capture(
                &window.root(),
                &dir.join(format!("integrations-{name}.png")),
            );
            crate::view_tests::press_set_up(&window);
            settle(Duration::from_millis(800));
            capture(&window.root(), &dir.join(format!("jobs-hubs-{name}.png")));
            window.open_jobs_for_test(&hub);
            settle(Duration::from_millis(800));
            capture(&window.root(), &dir.join(format!("jobs-setup-{name}.png")));
        }
    }
    let (window, _) = crate::view_tests::jobs_window();
    window.set_size(1280, 860);
    settle(Duration::from_millis(800));
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        window.integrations_pop_for_test();
        window.open_jobs_for_test(&hub);
        settle(Duration::from_millis(1000));
        capture(&window.root(), &dir.join(format!("jobs-{name}.png")));
        crate::view_tests::activate_jobs_row(&window, "Nightly fixes");
        settle(Duration::from_millis(1000));
        capture(&window.root(), &dir.join(format!("job-{name}.png")));
    }
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    window.integrations_pop_for_test();
    window.open_jobs_for_test(&hub);
    settle(Duration::from_millis(800));
    crate::view_tests::press(&window, "New job…");
    settle(Duration::from_millis(1000));
    let mut dialogs: Vec<adw::Dialog> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
    if let Some(dialog) = dialogs.into_iter().rfind(|dialog| dialog.is_mapped()) {
        capture(&dialog, &dir.join("new-job.png"));
        dialog.close();
        settle(Duration::from_millis(300));
    }
    window.integrations_pop_for_test();
    window.open_jobs_for_test(&herder_protocol::HostId::new("office-hub"));
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("jobs-member.png"));
}

/// Basecamp and Jira from Integrations (P42.7), against a hub with fake trackers: their rows,
/// the list of hubs, Basecamp's page with both connections, Jira's with its last error and the
/// API token dialog, a member's view, and a project's tasks with the source picker:
/// `cargo test -p herder-gtk trackers_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-trackers/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn trackers_screenshots() {
    use herder_protocol::Tracker;
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-trackers");
    let style = adw::StyleManager::default();
    let hub = herder_protocol::HostId::new("home-hub");
    let (window, _, _) = crate::view_tests::trackers_window();
    window.set_size(1280, 900);
    settle(Duration::from_millis(800));
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        window.integrations_pop_for_test();
        settle(Duration::from_millis(800));
        capture(
            &window.root(),
            &dir.join(format!("integrations-{name}.png")),
        );
        window
            .integrations_row("Basecamp")
            .expect("Basecamp's row")
            .emit_by_name::<()>("activated", &[]);
        settle(Duration::from_millis(800));
        capture(
            &window.root(),
            &dir.join(format!("basecamp-hubs-{name}.png")),
        );
        window.open_tracker_for_test(&hub, Tracker::Basecamp);
        settle(Duration::from_millis(1000));
        capture(&window.root(), &dir.join(format!("basecamp-{name}.png")));
        window.open_tracker_for_test(&hub, Tracker::Jira);
        settle(Duration::from_millis(1000));
        capture(&window.root(), &dir.join(format!("jira-{name}.png")));
    }
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    window.open_tracker_for_test(&hub, Tracker::Jira);
    settle(Duration::from_millis(800));
    crate::view_tests::press(&window, "Use an API token…");
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("jira-api-token.png"));
    window.dialog().force_close();
    settle(Duration::from_millis(300));
    window.open_tracker_for_test(&herder_protocol::HostId::new("office-hub"), Tracker::Jira);
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("jira-member.png"));
    window.pick_for_test(crate::lists::Section::Project(
        herder_protocol::ProjectId::new(crate::jobs::fixtures::PROJECT),
    ));
    settle(Duration::from_millis(500));
    let settings = window.open_project_settings_for_test();
    settle(Duration::from_millis(800));
    settings
        .rows()
        .into_iter()
        .filter_map(|row| row.downcast::<adw::ActionRow>().ok())
        .find(|row| row.subtitle().as_deref() == Some("On home-hub"))
        .expect("the tasks row")
        .emit_by_name::<()>("activated", &[]);
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("project-tasks.png"));
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut buttons);
    buttons
        .iter()
        .rfind(|b| b.label().as_deref() == Some("Add source…"))
        .expect("Add source")
        .emit_clicked();
    let shown = || {
        let mut dialogs: Vec<adw::AlertDialog> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
        dialogs.iter().any(|d| d.is_mapped())
    };
    for _ in 0..50 {
        if shown() {
            break;
        }
        settle(Duration::from_millis(100));
    }
    settle(Duration::from_millis(1500));
    capture(&window.root(), &dir.join("task-source.png"));
}

/// Tasks (P42.8), against a hub listing a task in every state: both sections in dark and
/// light, Start's project menu on an unlinked task, a refused Start, and a project's count
/// with Tasks filtered to it: `cargo test -p herder-gtk tasks_screenshots -- --ignored` writes
/// them to `docs/screenshots/linux-tasks/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn tasks_screenshots() {
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("linux-tasks");
    let style = adw::StyleManager::default();
    let (window, _, _) = crate::view_tests::tasks_window();
    window.set_size(1280, 1000);
    settle(Duration::from_millis(1000));
    for (scheme, name) in [
        (adw::ColorScheme::ForceDark, "dark"),
        (adw::ColorScheme::ForceLight, "light"),
    ] {
        style.set_color_scheme(scheme);
        window.pick_for_test(crate::lists::Section::Tasks);
        settle(Duration::from_millis(800));
        capture(&window.root(), &dir.join(format!("tasks-{name}.png")));
    }
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    let mut menus: Vec<gtk::MenuButton> = Vec::new();
    crate::window::find_all_for_test(&window.tasks_page_for_test(), &mut menus);
    let menu = menus
        .into_iter()
        .find(|m| m.label().as_deref() == Some("Start"))
        .expect("an unlinked task's Start");
    menu.popup();
    settle(Duration::from_millis(800));
    // The popover is a surface of its own, drawn apart from the window.
    capture(
        &menu.popover().expect("its projects"),
        &dir.join("start-in-project.png"),
    );
    menu.popdown();
    settle(Duration::from_millis(300));
    // The failed task's Start, which the hub refuses.
    crate::view_tests::press_task(&window, "Retire the old API keys", "Start");
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("start-refused.png"));
    window.pick_for_test(crate::lists::Section::Project(
        herder_protocol::ProjectId::new(crate::jobs::fixtures::PROJECT),
    ));
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("project-count.png"));
    window
        .project_tasks_for_test()
        .expect("the project's count")
        .emit_clicked();
    settle(Duration::from_millis(800));
    capture(&window.root(), &dir.join("tasks-filtered.png"));
}

/// The person `p1`'s personal agent, Juniper (P39.7): on `box` (h1), paired here and backing
/// up to the hub `hub`, the agent `s-agent`, a chat, with its helper `s-helper`, and the
/// person's own session `s-theme`; each with a summary. Returns the machines and each
/// session's events.
pub fn agent_fleet() -> (Vec<Machine>, Vec<(SessionKey, SessionUpdate)>) {
    use herder_protocol::{FleetHost, HostId, PersonId};
    let person = Some(PersonId::new("p1"));
    let agent = SessionHead {
        chat: true,
        title: Some("Juniper".into()),
        personal_agent: person.clone(),
        summary: Some("Runs your work: the padding fix and the dark theme.".into()),
        ..head("s-agent", None)
    };
    let helper = SessionHead {
        status: SessionStatus::Running,
        parent: Some(SessionId::new("s-agent")),
        title: Some("Fix the settings padding".into()),
        summary: Some("Fixes the settings page's padding on narrow windows.".into()),
        ..head("s-helper", Some("github.com/acme/app"))
    };
    let theme = SessionHead {
        title: Some("Dark theme for settings".into()),
        summary: Some("Adds a dark theme to the settings page, following the system.".into()),
        ..head("s-theme", Some("github.com/acme/app"))
    };
    let sessions = vec![agent, helper, theme];
    let mut paired = machine("h1", "box", sessions.clone());
    paired.person_id.clone_from(&person);
    let mut hub = machine(
        "hub",
        "hub",
        sessions
            .into_iter()
            .map(|head| SessionHead {
                host_id: Some(HostId::new("h1")),
                ..head
            })
            .collect(),
    );
    hub.person_id = person;
    hub.hosts = vec![FleetHost {
        addresses: Vec::new(),
        fingerprint: None,
        host_id: HostId::new("h1"),
        host_name: "box".into(),
        online: true,
        last_seen: Timestamp::now(),
        usage: None,
        relay: false,
    }];
    let key = |id: &str| SessionKey {
        host_id: herder_protocol::HostId::new("h1"),
        session_id: SessionId::new(id),
    };
    let mut agent_created = created("/home/ann/src/app", "main");
    if let EventBody::SessionCreated { chat, branch, .. } = &mut agent_created {
        *chat = true;
        *branch = None;
    }
    let updates = vec![
        (
            key("s-agent"),
            crate::lists::tests::update(
                "s-agent",
                vec![
                    agent_created,
                    item(
                        "a1",
                        "t1",
                        ItemBody::UserMessage {
                            text: "The settings page's padding is off on narrow windows.".into(),
                            attachments: Vec::new(),
                        },
                    ),
                    EventBody::ChildSpawned {
                        child_session_id: SessionId::new("s-helper"),
                        host_id: None,
                        task: "Fix the settings padding".into(),
                    },
                    item(
                        "a2",
                        "t1",
                        ItemBody::AssistantMessage {
                            text: "A helper is on it. I'll tell you when the fix is merged.".into(),
                        },
                    ),
                ],
            ),
        ),
        (
            key("s-helper"),
            crate::lists::tests::update(
                "s-helper",
                vec![created("/home/ann/src/app", "herder/padding")],
            ),
        ),
        (
            key("s-theme"),
            crate::lists::tests::update(
                "s-theme",
                vec![created("/home/ann/src/app", "herder/dark-theme")],
            ),
        ),
    ];
    (vec![paired, hub], updates)
}

/// The personal agent (P39.7): pinned at the top of the Board with the sessions' summaries,
/// its transcript with a helper card, and its settings on the hub's page:
/// `cargo test -p herder-gtk personal_agent_screenshots -- --ignored` writes them to
/// `docs/screenshots/p39-7/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn personal_agent_screenshots() {
    use herder_protocol::{CommandBody, CommandResult, HostId, PersonalAgent};
    adw::init().expect("libadwaita initializes");
    crate::theme::load();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let dir = out_dir("p39-7");
    let sender: crate::session_view::Sender = std::rc::Rc::new(|_, command| {
        Box::pin(async move {
            Ok(match command {
                CommandBody::GetPersonalAgent => CommandResult::PersonalAgent {
                    agent: PersonalAgent {
                        enabled: true,
                        name: "Juniper".into(),
                        named: true,
                        default_name: "Collie".into(),
                        prompt: "Merge once CI is green. Ask me before anything touches billing."
                            .into(),
                        session: None,
                        waiting: None,
                    },
                },
                _ => CommandResult::Applied,
            })
        })
    });
    let window = MainWindow::new(None);
    window.set_sender(std::rc::Rc::clone(&sender));
    let (fleet, updates) = agent_fleet();
    window.show_machines(&fleet);
    for (key, update) in &updates {
        window.apply(key, update);
    }
    window.present();
    window.set_size(1400, 720);
    window.open(&updates[0].0);
    settle(Duration::from_millis(1000));
    capture(&window.root(), &dir.join("linux-personal-agent.png"));
    window.open_hub_for_test(&HostId::new("hub"));
    settle(Duration::from_millis(1000));
    window.hub_scroll_to(10_000.0);
    settle(Duration::from_millis(500));
    capture(
        &window.root(),
        &dir.join("linux-personal-agent-settings.png"),
    );
}

/// Hub's four sections over the demo fleet, light and dark:
/// `cargo test -p herder-gtk hub_area_screenshots -- --ignored` writes them to
/// `docs/screenshots/linux-hub-area/`.
#[gtk::test]
#[ignore = "writes the PR's screenshots; needs a display"]
fn hub_area_screenshots() {
    let runtime = tokio::runtime::Runtime::new().expect("a tokio runtime");
    let _runtime = runtime.enter();
    let client = crate::app::open_demo().expect("the demo opens");
    let dir = out_dir("linux-hub-area");
    let window = demo_window(&client);
    window.pick_for_test(crate::lists::Section::Hub);
    let style = adw::StyleManager::default();
    for (scheme, name) in [
        (adw::ColorScheme::ForceLight, "light"),
        (adw::ColorScheme::ForceDark, "dark"),
    ] {
        style.set_color_scheme(scheme);
        for section in crate::hub::Section::ALL {
            window.hub_section_for_test(section);
            settle(Duration::from_millis(800));
            capture(
                &window.root(),
                &dir.join(format!("hub-{}-{name}.png", section.title().to_lowercase())),
            );
        }
    }
}
