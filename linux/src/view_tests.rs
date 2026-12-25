//! The session view in the window, fed the screenshots' demo session, with a sender that
//! records the commands instead of sending them.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, glib};

use herder_protocol::{
    AccountId, Answer, ApprovalDecision, ApprovalId, Bytes, CommandBody, CommandResult, EventBody,
    HostId, Image, PermissionMode, QuestionId, SessionId, SessionStatus, Timestamp,
};

use crate::images::tests::png;
use crate::lists::SessionKey;
use crate::screenshots::{
    IMAGE_GONE, IMAGE_NARROW, IMAGE_WIDE, machines, moment, reports_fleet, settle,
};
use crate::window::MainWindow;

fn api() -> SessionKey {
    SessionKey {
        host_id: HostId::new("h1"),
        session_id: SessionId::new("s-api"),
    }
}

/// A window showing the api session at `moment`, and the commands it sends.
fn open(name: &str) -> (MainWindow, Rc<RefCell<Vec<CommandBody>>>) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id, command| {
        assert_eq!(host_id, HostId::new("h1"));
        // Asked of every session someone prompted, for the acts-for banner.
        if command != CommandBody::ListPeople {
            log.borrow_mut().push(command);
        }
        Box::pin(async { Ok(CommandResult::Applied) })
    }));
    let (status, update) = moment(name);
    window.show_machines(&machines(status));
    window.apply(&api(), &update);
    window.open(&api());
    (window, sent)
}

fn has(texts: &[String], wanted: &str) -> bool {
    texts.iter().any(|text| text.contains(wanted))
}

#[gtk::test]
fn the_transcript_draws_items_tools_and_the_reply_footer() {
    let (window, _) = open("chat");
    let view = window.session_view();
    assert_eq!(view.key(), Some(api()));
    let texts = view.transcript_texts();
    for wanted in [
        "Add a health endpoint and test it.",
        "+ Thought: Where the router lives: src/api.rs builds it with Router::new.",
        "src/api.rs",
        "\"Router::new\" in src (3 matches)",
        "+6",
        "Run the tests",
        "cargo test --workspace",
        "20s",
        "Todos",
        "write the tests",
        "claude-main · claude-opus-4 · 1m 32s",
        "#12",
        // The reply streaming now, with its cursor.
        "Adding a Health checks section to README.md, after ▌",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // Tool calls are one row each until expanded.
    assert!(!has(&texts, "running 12 tests"), "{texts:?}");
    assert!(!has(&texts, "… 5 more lines"), "{texts:?}");
    view.toggle_tool("Run the tests");
    let texts = view.transcript_texts();
    assert!(has(&texts, "running 12 tests"), "{texts:?}");
    assert!(has(&texts, "… 5 more lines"), "{texts:?}");
    assert!(!has(&texts, "test result: ok. 12 passed; 0 failed"));
    view.toggle_tool("Run the tests");
    assert!(!has(&view.transcript_texts(), "running 12 tests"));
    // Inline Markdown is drawn, not shown.
    assert!(
        has(&texts, "I added GET /health; it returns 200"),
        "{texts:?}"
    );
    assert_eq!(view.bottom_child().as_deref(), Some("composer"));
}

#[gtk::test]
fn a_tool_call_is_redrawn_when_its_result_comes() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let call = crate::session::tests::item(
        "late",
        herder_protocol::ItemBody::ToolCall {
            name: "Read".to_owned(),
            input: serde_json::json!({"file_path": "/home/dev/.herder/worktrees/api/README.md"}),
        },
    );
    let mut update = crate::session::tests::events(vec![(None, call)]);
    update.events[0].seq = 100;
    window.apply(&api(), &update);
    let done = |texts: Vec<String>| texts.iter().filter(|text| *text == "✓").count();
    let before = done(view.transcript_texts());
    let result = crate::session::tests::item(
        "late-r",
        herder_protocol::ItemBody::ToolResult {
            call_id: herder_protocol::ItemId::new("late"),
            output: "# app".to_owned(),
            is_error: false,
        },
    );
    let mut update = crate::session::tests::events(vec![(None, result)]);
    update.events[0].seq = 101;
    window.apply(&api(), &update);
    let texts = view.transcript_texts();
    assert_eq!(done(texts.clone()), before + 1, "{texts:?}");
    assert!(has(&texts, "README.md"));
}

#[gtk::test]
fn an_approval_replaces_the_composer_and_its_buttons_answer_it() {
    let (window, sent) = open("approval");
    let view = window.session_view();
    assert_eq!(view.bottom_child().as_deref(), Some("request"));
    let texts = view.request_texts();
    for wanted in [
        "△ approval",
        "Bash",
        // Asked 12 s before the fixture was built; a second may have passed since.
        "asked 1",
        "$ rm -rf target/",
        "Allow",
        "Deny",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    view.click("Allow");
    settle(Duration::from_millis(50));
    assert_eq!(
        *sent.borrow(),
        [CommandBody::AnswerApproval {
            session_id: SessionId::new("s-api"),
            approval_id: ApprovalId::new("ap1"),
            decision: ApprovalDecision::Allow,
        }]
    );

    // Once resolved, the composer is back.
    let mut update = crate::session::tests::events(vec![(
        Some("dev"),
        EventBody::ApprovalResolved {
            approval_id: ApprovalId::new("ap1"),
            decision: ApprovalDecision::Allow.into(),
            answered_by: herder_protocol::Answerer::User,
        },
    )]);
    update.events[0].seq = 100;
    update.events[0].at = Timestamp::now();
    window.apply(&api(), &update);
    assert_eq!(view.bottom_child().as_deref(), Some("composer"));
    assert!(has(&view.transcript_texts(), "△ allowed Bash · by you"));
}

#[gtk::test]
fn a_question_is_answered_by_a_choice_or_in_words() {
    let (window, sent) = open("question");
    let view = window.session_view();
    let texts = view.request_texts();
    for wanted in [
        "Question",
        "Which heading level should the API page use?",
        "h2 under Reference",
        "h1, its own page",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    view.answer_choice(1);
    view.answer_text("an h3");
    settle(Duration::from_millis(50));
    let question = |answer| CommandBody::AnswerQuestion {
        session_id: SessionId::new("s-api"),
        question_id: QuestionId::new("q1"),
        images: Vec::new(),
        files: Vec::new(),
        answer,
    };
    assert_eq!(
        *sent.borrow(),
        [
            question(Answer::Choice { index: 1 }),
            question(Answer::Text {
                text: "an h3".to_owned()
            }),
        ]
    );
}

/// Questions asked together are answered here one after another, with Back to change an earlier
/// answer, and all go to the machine with the last.
#[gtk::test]
fn questions_asked_together_go_back_and_send_with_the_last() {
    let (window, sent) = open("questions");
    let view = window.session_view();
    assert!(has(&view.request_texts(), "Which heading level"));
    view.answer_choice(0);
    settle(Duration::from_millis(50));
    assert!(
        sent.borrow().is_empty(),
        "held until the last: {:?}",
        sent.borrow()
    );
    assert!(has(&view.request_texts(), "error codes"));

    view.go_back();
    settle(Duration::from_millis(50));
    assert!(has(&view.request_texts(), "Which heading level"));
    let mut rows: Vec<gtk::Box> = Vec::new();
    crate::window::find_all_for_test(&view.request_box(), &mut rows);
    assert!(rows.iter().any(|row| row.has_css_class("chosen")));
    view.answer_choice(1);
    settle(Duration::from_millis(50));
    assert!(sent.borrow().is_empty());
    view.answer_choice(0);
    settle(Duration::from_millis(50));
    let question = |id: &str, index| CommandBody::AnswerQuestion {
        session_id: SessionId::new("s-api"),
        question_id: QuestionId::new(id),
        images: Vec::new(),
        files: Vec::new(),
        answer: Answer::Choice { index },
    };
    assert_eq!(*sent.borrow(), [question("q1", 1), question("q2", 0)]);
}

#[gtk::test]
fn a_long_questions_text_scrolls_and_its_choices_stay_in_view() {
    let (window, _) = open("long-question");
    window.present();
    window.set_size(420, 700);
    settle(Duration::from_millis(400));
    let card = window.session_view().request_box();
    let mut scrolls: Vec<gtk::ScrolledWindow> = Vec::new();
    crate::window::find_all_for_test(&card, &mut scrolls);
    let text = scrolls
        .iter()
        .find(|scroll| scroll.has_css_class("question-text"))
        .expect("the question's text scrolls");
    assert!(
        text.height() <= crate::session_view::QUESTION_HEIGHT + 2,
        "the question's text is {} tall",
        text.height()
    );
    assert!(
        text.height() >= 60,
        "the question shows {} of its text",
        text.height()
    );
    let mut lists: Vec<gtk::ListBox> = Vec::new();
    crate::window::find_all_for_test(&card, &mut lists);
    let choices = lists.first().expect("the choices are shown");
    assert!(choices.is_mapped() && choices.height() > 0);
    for scroll in &scrolls {
        assert!(
            !choices.is_ancestor(scroll),
            "the choices scroll with the question's text"
        );
    }
}

#[gtk::test]
fn the_composer_sends_prompts_which_wait_marked_until_they_join() {
    let (window, sent) = open("chat");
    let view = window.session_view();
    view.submit("  Also add a changelog entry.\n");
    view.submit("   ");
    settle(Duration::from_millis(50));
    assert_eq!(
        *sent.borrow(),
        [CommandBody::SendPrompt {
            session_id: SessionId::new("s-api"),
            text: "Also add a changelog entry.".to_owned(),
            files: Vec::new(),
            images: Vec::new(),
        }]
    );
    // A turn runs: the prompt waits, queued.
    let texts = view.transcript_texts();
    assert!(has(&texts, "QUEUED"), "{texts:?}");
    let message = crate::session::tests::item(
        "u3",
        herder_protocol::ItemBody::UserMessage {
            text: "Also add a changelog entry.".to_owned(),
            attachments: Vec::new(),
        },
    );
    let mut update = crate::session::tests::events(vec![(Some("dev"), message)]);
    update.events[0].seq = 100;
    window.apply(&api(), &update);
    let texts = view.transcript_texts();
    assert!(!has(&texts, "QUEUED"), "{texts:?}");
    assert_eq!(
        texts
            .iter()
            .filter(|t| *t == "Also add a changelog entry.")
            .count(),
        1
    );

    // A refusal takes the prompt back off.
    window.set_sender(Rc::new(|_, _| {
        Box::pin(async { Err("the session is archived".to_owned()) })
    }));
    view.submit("One more.");
    assert!(has(&view.transcript_texts(), "One more."));
    until("the prompt back in the composer", || {
        view.prompt() == "One more."
    });
    assert!(!has(&view.transcript_texts(), "One more."));
}

/// Runs the main loop until `done` holds, for at most 10 s.
fn until(what: &str, done: impl Fn() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(
            std::time::Instant::now() < end,
            "timed out waiting for {what}"
        );
        settle(Duration::from_millis(10));
    }
}

/// Attach leads the controls row, as a +, and Send ends it: a click meant for one never lands
/// on the other.
#[gtk::test]
fn the_composer_leads_with_attach_and_ends_with_send() {
    let (window, _) = open("chat");
    let controls = window.session_view().composer_controls();
    assert_eq!(
        controls.first().map(String::as_str),
        Some("list-add-symbolic"),
        "{controls:?}"
    );
    assert_eq!(
        controls.last().map(String::as_str),
        Some("go-up-symbolic"),
        "{controls:?}"
    );
}

/// The row holds the account and the model only: the permission mode, set once and left, is
/// picked in the model's popover, so the model's name keeps the room.
#[gtk::test]
fn the_permission_mode_is_in_the_model_menu_not_the_row() {
    let (window, _) = open("chat");
    let view = window.session_view();
    assert_eq!(view.composer_menus(), 2);
    assert!(view.modes_in_model_menu());
}

/// The editor keeps at least a line, so its placeholder never sits over the controls.
#[gtk::test]
fn the_composer_editor_is_at_least_a_line_tall() {
    let (window, _) = open("switched");
    window.present();
    window.set_size(1100, 760);
    settle(Duration::from_millis(300));
    let height = window.session_view().editor_height();
    assert!(height >= 32, "the editor is {height} px tall");
}

#[gtk::test]
fn the_composer_attaches_images_and_sends_them_with_the_prompt() {
    let (window, sent) = open("chat");
    let view = window.session_view();
    let red = png(40, 30, 0xf776_8eff);
    let blue = png(30, 40, 0x7aa2_f7ff);
    view.attach_image(red.clone());
    until("the first image", || view.attached().len() == 1);
    view.attach_image(blue.clone());
    until("the second image", || view.attached().len() == 2);
    // What is not an image is refused, with a toast, and nothing joins.
    view.attach_image(b"not an image".to_vec());
    settle(Duration::from_millis(200));
    assert_eq!(view.attached().len(), 2);

    view.remove_attached(0);
    assert_eq!(view.attached(), ["image/png"]);
    view.submit("The layout is off here.");
    // An image alone is a prompt too.
    view.attach_image(red.clone());
    until("the image", || view.attached().len() == 1);
    view.submit("");
    settle(Duration::from_millis(50));
    assert!(view.attached().is_empty());
    let image = |data: Vec<u8>| Image {
        media_type: "image/png".to_owned(),
        data: Bytes(data),
    };
    assert_eq!(
        *sent.borrow(),
        [
            CommandBody::SendPrompt {
                session_id: SessionId::new("s-api"),
                text: "The layout is off here.".to_owned(),
                files: Vec::new(),
                images: vec![image(blue)],
            },
            CommandBody::SendPrompt {
                session_id: SessionId::new("s-api"),
                text: String::new(),
                files: Vec::new(),
                images: vec![image(red)],
            },
        ]
    );
    // While they wait, queued, the prompts show their images.
    assert_eq!(view.message_thumbs(), [true, true]);
}

/// Send pressed while an image is still loading waits for it: the text and the image go
/// together, not the text alone with the image left for the next prompt.
#[gtk::test]
fn a_prompt_sent_while_its_image_loads_takes_the_image() {
    let (window, sent) = open("chat");
    let view = window.session_view();
    let red = png(40, 30, 0xf776_8eff);
    view.attach_image(red.clone());
    view.submit("What is wrong here?");
    assert!(sent.borrow().is_empty(), "it waits for the image");
    until("the prompt", || !sent.borrow().is_empty());
    assert!(view.attached().is_empty());
    assert_eq!(
        *sent.borrow(),
        [CommandBody::SendPrompt {
            session_id: SessionId::new("s-api"),
            text: "What is wrong here?".to_owned(),
            files: Vec::new(),
            images: vec![Image {
                media_type: "image/png".to_owned(),
                data: Bytes(red),
            }],
        }]
    );
}

/// A reply the test decides: pending until [`DeferredReply::answer`] gives it.
#[derive(Clone, Default)]
struct DeferredReply(Rc<RefCell<Deferred>>);

#[derive(Default)]
struct Deferred {
    reply: Option<Result<CommandResult, String>>,
    waker: Option<Waker>,
}

impl DeferredReply {
    fn new() -> Self {
        Self::default()
    }

    /// Gives the reply and wakes whoever waits for it.
    fn answer(&self, reply: Result<CommandResult, String>) {
        let waker = {
            let mut deferred = self.0.borrow_mut();
            deferred.reply = Some(reply);
            deferred.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl Future for DeferredReply {
    type Output = Result<CommandResult, String>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut deferred = self.get_mut().0.borrow_mut();
        match deferred.reply.take() {
            Some(reply) => Poll::Ready(reply),
            None => {
                deferred.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// A prompt the machine was sent and has not answered yet.
struct HeldPrompt {
    text: String,
    images: Vec<Image>,
    reply: DeferredReply,
}

/// Answers every command at once but prompts to `h1`, which wait for the test.
fn holding_sender() -> (crate::session_view::Sender, Rc<RefCell<Vec<HeldPrompt>>>) {
    let held: Rc<RefCell<Vec<HeldPrompt>>> = Rc::default();
    let log = Rc::clone(&held);
    let sender: crate::session_view::Sender =
        Rc::new(move |host_id, command| -> crate::session_view::Reply {
            assert_eq!(host_id, HostId::new("h1"));
            match command {
                CommandBody::SendPrompt { text, images, .. } => {
                    let reply = DeferredReply::new();
                    log.borrow_mut().push(HeldPrompt {
                        text,
                        images,
                        reply: reply.clone(),
                    });
                    Box::pin(reply)
                }
                _ => Box::pin(async { Ok(CommandResult::Applied) }),
            }
        });
    (sender, held)
}

#[gtk::test]
fn a_refused_prompt_returns_to_the_composer_ahead_of_later_text_and_images() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let (sender, held) = holding_sender();
    window.set_sender(sender);
    let red = png(40, 30, 0xf776_8eff);
    let blue = png(30, 40, 0x7aa2_f7ff);
    view.attach_image(red.clone());
    until("the prompt's image", || view.attached().len() == 1);
    view.submit("Refused text.");
    until("the prompt sent", || held.borrow().len() == 1);
    assert!(view.attached().is_empty());
    assert!(has(&view.transcript_texts(), "Refused text."));
    // Typed and attached since the prompt went.
    view.type_prompt("Typed since.");
    view.attach_image(blue.clone());
    until("the later image", || view.attached().len() == 1);

    let refusal = "the session is archived and read-only";
    held.borrow()[0].reply.answer(Err(refusal.to_owned()));
    until("the refused prompt back", || {
        view.prompt() == "Refused text.\n\nTyped since." && view.attached().len() == 2
    });
    // Off the transcript, and the composer holds it ahead of what came later.
    assert!(!has(&view.transcript_texts(), "Refused text."));
    // Sent again, the restored image goes ahead of the one attached since.
    view.press_in_prompt(gdk::Key::Return);
    until("the prompt sent again", || held.borrow().len() == 2);
    let held = held.borrow();
    assert_eq!(held[1].text, "Refused text.\n\nTyped since.");
    let image = |data: Vec<u8>| Image {
        media_type: "image/png".to_owned(),
        data: Bytes(data),
    };
    assert_eq!(held[1].images, [image(red), image(blue)]);
}

#[gtk::test]
fn a_refused_prompt_goes_to_its_sessions_draft_when_another_is_open() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let (sender, held) = holding_sender();
    window.set_sender(sender);
    let red = png(40, 30, 0xf776_8eff);
    view.attach_image(red.clone());
    until("the prompt's image", || view.attached().len() == 1);
    view.submit("Refused on A.");
    until("the prompt sent", || held.borrow().len() == 1);
    // Typed on A after sending, it stays in A's draft when B opens.
    view.append_prompt("Typed on A.");
    let buffer = view.prompt_buffer();
    buffer.place_cursor(&buffer.iter_at_offset(3));
    let docs = SessionKey {
        host_id: api().host_id,
        session_id: SessionId::new("s-docs"),
    };
    window.open(&docs);
    assert_eq!(view.key(), Some(docs.clone()));
    assert_eq!(view.prompt(), "");
    view.append_prompt("Typed on B.");

    held.borrow()[0]
        .reply
        .answer(Err("the session is archived and read-only".to_owned()));
    until("the refused prompt in A's draft", || {
        view.draft_text(&api()).as_deref() == Some("Refused on A.\n\nTyped on A.")
    });
    // B's composer is its own.
    assert_eq!(view.prompt(), "Typed on B.");
    assert!(view.attached().is_empty());

    // Back on A, the refused prompt waits ahead of what was typed on A before leaving.
    window.open(&api());
    assert_eq!(view.key(), Some(api()));
    assert_eq!(view.prompt(), "Refused on A.\n\nTyped on A.");
    // The cursor kept its place in the typed text, after "Typ".
    assert_eq!(
        buffer.cursor_position(),
        3 + "Refused on A.\n\n".chars().count() as i32
    );
    assert_eq!(view.attached(), ["image/png"]);
    assert!(!has(&view.transcript_texts(), "Refused on A."));
    // Its image is the one sent with it.
    view.press_in_prompt(gdk::Key::Return);
    until("the prompt sent again", || held.borrow().len() == 2);
    let held = held.borrow();
    assert_eq!(held[1].text, "Refused on A.\n\nTyped on A.");
    assert_eq!(
        held[1].images,
        [Image {
            media_type: "image/png".to_owned(),
            data: Bytes(red),
        }]
    );
}

#[gtk::test]
fn prompts_refused_together_go_back_in_the_order_sent() {
    let docs = SessionKey {
        host_id: api().host_id,
        session_id: SessionId::new("s-docs"),
    };
    let images = [png(40, 30, 0xf776_8eff), png(30, 40, 0x7aa2_f7ff)];
    for (away, last_first) in [(false, false), (false, true), (true, false), (true, true)] {
        let (window, _) = open("chat");
        let view = window.session_view();
        let (sender, held) = holding_sender();
        window.set_sender(sender);
        for (text, image) in ["First.", "Second."].into_iter().zip(&images) {
            view.attach_image(image.clone());
            until("the prompt's image", || view.attached().len() == 1);
            view.submit(text);
        }
        until("both prompts sent", || held.borrow().len() == 2);
        view.type_prompt("Third.");
        if away {
            window.open(&docs);
        }
        let mut order: Vec<usize> = (0..2).collect();
        if last_first {
            order.reverse();
        }
        for at in order {
            held.borrow()[at]
                .reply
                .answer(Err("the session is archived and read-only".to_owned()));
        }
        let whole = "First.\n\nSecond.\n\nThird.";
        if away {
            until("the refusals in A's draft", || {
                view.draft_text(&api()).as_deref() == Some(whole)
            });
            assert_eq!(view.prompt(), "");
            window.open(&api());
        } else {
            until("the refusals back", || view.prompt() == whole);
        }
        assert_eq!(view.prompt(), whole, "{away} {last_first}");
        assert_eq!(view.attached().len(), 2, "{away} {last_first}");
        view.press_in_prompt(gdk::Key::Return);
        until("the prompts sent again", || held.borrow().len() == 3);
        let held = held.borrow();
        let image = |data: &[u8]| Image {
            media_type: "image/png".to_owned(),
            data: Bytes(data.to_vec()),
        };
        assert_eq!(held[2].text, whole, "{away} {last_first}");
        assert_eq!(
            held[2].images,
            [image(&images[0]), image(&images[1])],
            "{away} {last_first}"
        );
        window.root().close();
    }
}

/// What was put back and then changed stays as the user has it: a prompt refused later goes
/// ahead of edited text, and its image ahead of those attached since.
#[gtk::test]
fn a_later_refusal_keeps_what_was_changed_in_one_put_back() {
    for edited in [true, false] {
        let (window, _) = open("chat");
        let view = window.session_view();
        let (sender, held) = holding_sender();
        window.set_sender(sender);
        let images = [
            png(40, 30, 0xf776_8eff),
            png(30, 40, 0x7aa2_f7ff),
            png(20, 20, 0x9ece_6aff),
        ];
        for (text, image) in ["First.", "Second."].into_iter().zip(&images) {
            view.attach_image(image.clone());
            until("the prompt's image", || view.attached().len() == 1);
            view.submit(text);
        }
        until("both prompts sent", || held.borrow().len() == 2);
        let refuse = |at: usize| {
            held.borrow()[at]
                .reply
                .answer(Err("the session is archived and read-only".to_owned()));
        };
        refuse(0);
        until("the first prompt back", || view.prompt() == "First.");
        view.remove_attached(0);
        view.attach_image(images[2].clone());
        until("the new image", || view.attached().len() == 1);
        if edited {
            view.append_prompt(" Please.");
        }
        refuse(1);
        let whole = if edited {
            "Second.\n\nFirst. Please."
        } else {
            "First.\n\nSecond."
        };
        until("the second prompt back", || view.prompt() == whole);
        view.press_in_prompt(gdk::Key::Return);
        until("the prompts sent again", || held.borrow().len() == 3);
        let held = held.borrow();
        let image = |data: &[u8]| Image {
            media_type: "image/png".to_owned(),
            data: Bytes(data.to_vec()),
        };
        assert_eq!(held[2].text, whole, "{edited}");
        assert_eq!(
            held[2].images,
            [image(&images[1]), image(&images[2])],
            "{edited}"
        );
        window.root().close();
    }
}

/// A prompt whose Send waits for its image does not go once a refused one joins it: the two
/// wait in the composer.
#[gtk::test]
fn a_refusal_stops_the_send_that_waits_for_an_image() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let (sender, held) = holding_sender();
    window.set_sender(sender);
    view.submit("First.");
    until("the first prompt sent", || held.borrow().len() == 1);
    // Second waits for its image; First's refusal comes before the image is in.
    view.hold_image_loading();
    view.submit("Second.");
    assert_eq!(held.borrow().len(), 1, "Second waits for its image");
    held.borrow()[0]
        .reply
        .answer(Err("the session is archived and read-only".to_owned()));
    until("the first prompt back", || {
        view.prompt() == "First.\n\nSecond."
    });
    view.finish_image_loading();
    settle(Duration::from_millis(50));
    // The image is in, but Second's Send had been called off: nothing went.
    assert_eq!(view.prompt(), "First.\n\nSecond.");
    assert_eq!(held.borrow().len(), 1);
    // Sent again, both go together.
    view.press_in_prompt(gdk::Key::Return);
    until("both sent", || held.borrow().len() == 2);
    assert_eq!(held.borrow()[1].text, "First.\n\nSecond.");
}

#[gtk::test]
fn only_the_refused_prompt_leaves_the_transcript() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let (sender, held) = holding_sender();
    window.set_sender(sender);
    view.submit("Again.");
    view.submit("Again.");
    until("both prompts sent", || held.borrow().len() == 2);
    let count = |texts: &[String]| {
        texts
            .iter()
            .filter(|text| text.as_str() == "Again.")
            .count()
    };
    assert_eq!(count(&view.transcript_texts()), 2);

    held.borrow()[0]
        .reply
        .answer(Err("the session is archived and read-only".to_owned()));
    until("the first prompt back", || {
        view.prompt() == "Again." && count(&view.transcript_texts()) == 1
    });
    // The other, with the same text, still waits in the transcript.
    let texts = view.transcript_texts();
    assert_eq!(count(&texts), 1, "{texts:?}");
    assert!(has(&texts, "QUEUED"), "{texts:?}");
}

#[gtk::test]
fn a_prompts_images_are_fetched_once_and_open_full_size() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let fetched = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&fetched);
    window.set_sender(Rc::new(move |_, command| {
        let CommandBody::GetAttachment { attachment_id, .. } = command else {
            return Box::pin(async { Ok(CommandResult::Applied) });
        };
        log.borrow_mut().push(attachment_id.to_string());
        let reply = if attachment_id.as_str() == IMAGE_GONE {
            Err("the hub holds no image".to_owned())
        } else {
            Ok(CommandResult::Attachment {
                media_type: "image/png".to_owned(),
                data: Bytes(png(64, 48, 0x9ece_6aff)),
            })
        };
        Box::pin(async move { reply })
    }));
    let (status, update) = moment("images");
    window.show_machines(&machines(status));
    window.apply(&api(), &update);
    window.open(&api());
    let view = window.session_view();
    // A card each while they load.
    assert_eq!(view.message_thumbs(), [false, false, false]);
    until("the images", || {
        view.message_thumbs() == [true, true]
            && has(&view.transcript_texts(), "Image not available")
    });
    // Redrawn, the session fetches none again.
    window.apply(&api(), &update);
    settle(Duration::from_millis(100));
    assert_eq!(
        *fetched.borrow(),
        [IMAGE_WIDE, IMAGE_NARROW, IMAGE_GONE],
        "each once"
    );

    assert!(window.root().visible_dialog().is_none());
    view.open_image();
    settle(Duration::from_millis(100));
    let dialog = window.root().visible_dialog().expect("the image opens");
    assert_eq!(dialog.title(), "Image");
}

#[gtk::test]
fn the_controls_switch_account_provider_model_and_mode() {
    let (window, sent) = open("chat");
    let view = window.session_view();
    assert_eq!(
        view.controls(),
        ("claude-main".into(), "claude-opus-4".into(), "Ask".into())
    );
    // Same provider: the conversation continues; another provider replays the transcript.
    view.pick_account(1);
    view.pick_account(2);
    // The current account changes nothing.
    view.pick_account(0);
    view.pick_model("claude-sonnet-4");
    view.pick_model("claude-opus-4");
    view.pick_mode(PermissionMode::AutoEdit);
    view.pick_mode(PermissionMode::Ask);
    settle(Duration::from_millis(50));
    let s = || SessionId::new("s-api");
    assert_eq!(
        *sent.borrow(),
        [
            CommandBody::SwitchAccount {
                session_id: s(),
                account_id: AccountId::new("claude-alt"),
            },
            CommandBody::SwitchProvider {
                session_id: s(),
                account_id: AccountId::new("codex-work"),
                model: None,
            },
            CommandBody::SetModel {
                session_id: s(),
                model: "claude-sonnet-4".to_owned(),
            },
            CommandBody::SetPermissionMode {
                session_id: s(),
                mode: PermissionMode::AutoEdit,
            },
        ]
    );
}

#[gtk::test]
fn an_archived_session_or_a_hubs_has_no_composer() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let (_, update) = moment("chat");
    let mut fleet = machines(SessionStatus::Archived);
    window.show_machines(&fleet);
    window.apply(&api(), &update);
    assert_eq!(view.bottom_child().as_deref(), Some("read-only"));
    fleet = machines(SessionStatus::Idle);
    window.show_machines(&fleet);
    assert_eq!(view.bottom_child().as_deref(), Some("composer"));
    // Gone from its machine, it closes.
    fleet[0]
        .sessions
        .retain(|head| head.session_id.as_str() != "s-api");
    window.show_machines(&fleet);
    assert_eq!(view.key(), None);
}

#[gtk::test]
fn the_sessions_prs_list_over_the_transcript_open_link_and_unlink() {
    let (window, sent) = open("chat");
    let view = window.session_view();
    let texts = view.pr_texts();
    for wanted in [
        "#9",
        "Document the health endpoint",
        "draft",
        "#12",
        "Add a health endpoint",
        "open",
        "herder/api",
    ] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    // Each check is its mark, then its word.
    for wanted in [["…", "ci"], ["✓", "ci"], ["…", "review"], ["✓", "merge"]] {
        assert!(
            texts.windows(2).any(|pair| pair == wanted),
            "{wanted:?} in {texts:?}"
        );
    }
    // Live first, in the order they were linked.
    let rows = view.pr_rows();
    assert_eq!(rows.len(), 2);

    // A row opens its PR in the browser.
    rows[0].emit_by_name::<()>("activate", &[]);
    crate::prs::OPENED.with(|opened| {
        assert_eq!(
            opened.borrow().last().map(String::as_str),
            Some("https://github.com/org/app/pull/12")
        );
    });

    // Its menu unlinks it, once confirmed.
    rows[0]
        .activate_action("pr.unlink", None)
        .expect("the row unlinks");
    let dialog = window
        .root()
        .visible_dialog()
        .and_downcast::<adw::AlertDialog>()
        .expect("the confirmation");
    assert_eq!(
        dialog.heading().as_deref(),
        Some("Unlink pull request #12 from this session?")
    );
    dialog.emit_by_name::<()>("response", &[&crate::destructive::CONFIRM]);
    dialog.force_close();

    // The session's menu links another by its link.
    view.link_pr_for_test();
    let dialog = window
        .root()
        .visible_dialog()
        .and_downcast::<adw::AlertDialog>()
        .expect("the link dialog");
    assert!(!dialog.is_response_enabled("link"));
    let entry = dialog
        .extra_child()
        .and_downcast::<gtk::Entry>()
        .expect("its entry");
    entry.set_text("https://github.com/org/app/pull/41");
    assert!(dialog.is_response_enabled("link"));
    dialog.emit_by_name::<()>("response", &[&"link"]);
    dialog.force_close();
    settle(Duration::from_millis(50));
    assert_eq!(
        *sent.borrow(),
        [
            CommandBody::UnlinkPr {
                session_id: SessionId::new("s-api"),
                number: 12,
            },
            CommandBody::LinkPr {
                session_id: SessionId::new("s-api"),
                number: 41,
            },
        ]
    );

    // Read-only, it can neither link nor unlink.
    window.show_machines(&machines(SessionStatus::Archived));
    assert!(!view.can_link_pr());
    let rows = view.pr_rows();
    assert!(rows[0].activate_action("pr.unlink", None).is_err());
}

#[gtk::test]
fn the_list_goes_once_every_pr_is_unlinked() {
    let (window, _) = open("chat");
    let view = window.session_view();
    let mut update = crate::session::tests::events(vec![
        (None, EventBody::PrUnlinked { number: 12 }),
        (None, EventBody::PrUnlinked { number: 9 }),
    ]);
    for (event, seq) in update.events.iter_mut().zip(100..) {
        event.seq = seq;
    }
    window.apply(&api(), &update);
    assert!(view.pr_texts().is_empty());
    assert!(has(&view.transcript_texts(), "pull request #12 unlinked"));
}

#[gtk::test]
fn an_owner_removes_an_account_after_confirming_and_sees_a_refusal() {
    let (window, sent) = open("chat");
    let mut fleet = machines(SessionStatus::Idle);
    let mut hub = fleet[0].accounts[0].clone();
    hub.account_id = AccountId::new("hub-claude");
    hub.label = "Claude (hub)".to_owned();
    hub.hub_login = Some("claude-team".to_owned());
    fleet[0].accounts.push(hub);
    window.show_machines(&fleet);
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    window.open_machine(&HostId::new("h1"));
    settle(Duration::from_millis(50));
    // What the page's sections asked the machine for.
    sent.borrow_mut().clear();
    // Identifiers carry word joiners so they never break inside; compare their words.
    let plain = |texts: Vec<String>| -> Vec<String> {
        texts
            .into_iter()
            .map(|text| text.replace(['\u{2060}', '\u{200B}'], ""))
            .collect()
    };
    let texts = plain(window.hub_texts());
    for wanted in [
        "Accounts",
        "Claude (work)",
        "codex",
        "Claude (hub)",
        "Hub · all machines",
    ] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    // The hub's login has no remove: it is removed on the hub.
    let removes = window.machines_buttons("Remove account…");
    assert_eq!(removes.len(), 3);

    // Cancelling sends nothing.
    removes[2].emit_clicked();
    settle(Duration::from_millis(50));
    let texts = plain(window.window_texts());
    assert!(
        has(&texts, "Remove Codex login Codex from box?"),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.starts_with("Reaches only box.")
                && text
                    .contains("The sign-in stays on box’s disk, so adding it again is instant.")),
        "{texts:?}"
    );
    window.respond("cancel");
    settle(Duration::from_millis(50));
    assert!(sent.borrow().is_empty());

    removes[2].emit_clicked();
    settle(Duration::from_millis(50));
    window.respond(crate::destructive::CONFIRM);
    settle(Duration::from_millis(50));
    assert_eq!(
        *sent.borrow(),
        [CommandBody::RemoveAccount {
            account_id: AccountId::new("codex-work")
        }]
    );

    // The daemon's refusal shows as the app's other refusals do.
    let refusal = "1 unarchived session runs on account codex-work; archive it first: s-api";
    window.set_sender(Rc::new(move |_, _| {
        Box::pin(async move { Err(refusal.to_owned()) })
    }));
    removes[2].emit_clicked();
    settle(Duration::from_millis(50));
    window.respond(crate::destructive::CONFIRM);
    until("the refusal", || has(&window.window_texts(), refusal));

    // A member sees the accounts but cannot remove them.
    fleet[0].role = Some(herder_protocol::Role::Member);
    window.show_machines(&fleet);
    assert!(has(&plain(window.hub_texts()), "Claude (work)"));
    assert!(window.machines_buttons("Remove account…").is_empty());
}

/// A fleet of two hubs, each with its machines, and a machine that syncs to neither.
pub(crate) fn two_hubs() -> Vec<herder_client_core::Machine> {
    use crate::lists::tests::machine;
    let host = |id: &str| -> herder_protocol::FleetHost {
        serde_json::from_value(serde_json::json!({ "host_id": id, "host_name": id, "online": true, "last_seen": "2026-11-01T00:00:00Z" }))
            .expect("a host")
    };
    let mut home = machine("home-hub", "home-hub", Vec::new());
    home.hosts = vec![host("devbox"), host("laptop")];
    let mut office = machine("office-hub", "office-hub", Vec::new());
    office.hosts = vec![host("studio")];
    // Every hub has a certificate of its own.
    office.fingerprint = "cd".repeat(32);
    office.role = Some(herder_protocol::Role::Member);
    let mut laptop = machine("laptop", "laptop", Vec::new());
    laptop.connection = herder_client_core::ConnectionState::Disconnected {
        error: "asleep".to_owned(),
    };
    vec![
        home,
        office,
        machine("devbox", "devbox", Vec::new()),
        laptop,
        machine("studio", "studio", Vec::new()),
        machine("spare", "spare", Vec::new()),
    ]
}

/// The machines this device was asked to sign in to, by a link's dialog.
pub type Logins = Rc<RefCell<Vec<herder_client_core::FleetMachine>>>;

/// The WireGuard configs imported, by name.
pub(crate) type Imported = Rc<RefCell<Vec<String>>>;

pub(crate) struct FakeOps(pub(crate) Logins, pub(crate) Imported);

impl crate::machines::MachineOps for FakeOps {
    fn reconnect(&self, _: HostId) {}
    fn rename(&self, _: HostId, _: String) -> Result<(), String> {
        Ok(())
    }
    fn forget(&self, _: HostId) -> Result<(), String> {
        Ok(())
    }
    /// Waits for an approval that never comes, showing the code the machine gave; a machine
    /// in 10.99.0.0/16, the home network of a device away, can't be reached until a WireGuard
    /// config is imported.
    fn log_in(
        &self,
        machine: herder_client_core::FleetMachine,
        shown: Box<dyn Fn(String)>,
        done: Box<dyn FnOnce(Result<String, crate::machines::Failed>)>,
    ) {
        let away = machine.hosts.iter().all(|host| host.starts_with("10.99."));
        self.0.borrow_mut().push(machine);
        if away && self.1.borrow().is_empty() {
            // Later, as the client answers: never within the response that asked.
            glib::idle_add_local_once(move || {
                done(Err(crate::machines::Failed::Unreachable(
                    "timed out".to_owned(),
                )))
            });
            return;
        }
        shown("K7Q-4PD".to_owned());
    }
    fn share(&self, done: Box<dyn FnOnce(Result<herder_client_core::FleetLink, String>)>) {
        done(Ok(shared_link()));
    }
    fn install_provider(
        &self,
        _: HostId,
        _: herder_protocol::Provider,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        done(Ok(()));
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
    fn import_wireguard(&self, name: String, _: String) -> Result<(), String> {
        self.1.borrow_mut().push(name);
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

/// The `herder://fleet` link Add › A device of yours shares: the hub with its sign-in pass,
/// at a home address, then a machine behind it.
pub fn link_with_pass() -> herder_client_core::FleetLink {
    use herder_client_core::{FleetLink, FleetMachine, FleetPerson};
    use herder_protocol::{SignInPass, WireGuardEnrollment, WireGuardPass};
    let fp = |c: &str| c.repeat(64);
    let pass = SignInPass {
        wireguard: Some(WireGuardPass {
            private_key: "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=".into(),
            enrollment: WireGuardEnrollment {
                endpoint: "home.example.net:51900".into(),
                hub_public_key: "HIgo9xNzJMWLKASShiTqIybxZ0U3wGLiUeJ1PKf8ykw=".into(),
                address: "10.247.255.254".into(),
                hub_address: "10.247.0.1:7447".into(),
            },
        }),
        relay: None,
    };
    let hub_id = HostId::new("home-hub");
    FleetLink {
        person: FleetPerson {
            name: "alice".into(),
            passkeys: vec!["Y3JlZC0x".into()],
        },
        machines: vec![
            FleetMachine {
                hosts: vec!["192.168.1.5:7447".into()],
                fingerprint: fp("a"),
                name: Some("home-hub".into()),
                host_id: Some(hub_id.clone()),
                pass: Some(pass),
            },
            FleetMachine {
                hosts: vec!["192.168.1.9:7447".into(), format!("hub://{hub_id}")],
                fingerprint: fp("b"),
                name: Some("devbox".into()),
                host_id: Some(HostId::new("devbox")),
                pass: None,
            },
        ],
    }
}

/// A window whose Add a machine dialog took [`link_with_pass`] and is waiting for the code it
/// shows to be approved, with the machines it was asked to sign in to.
pub fn joining_with_pass() -> (MainWindow, Logins) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let logins: Logins = Rc::default();
    window.set_ops(Rc::new(FakeOps(Rc::clone(&logins), Rc::default())));
    window.show_machines(&two_hubs());
    window.root().present();
    window.open_link(&link_with_pass().to_string());
    until("the add-machine dialog", || {
        settle(Duration::from_millis(10));
        has(&window.window_texts(), "Add machine")
    });
    window.respond("sign-in");
    until("the code", || {
        settle(Duration::from_millis(10));
        window
            .window_texts()
            .iter()
            .any(|text| text.contains("K7Q-4PD"))
    });
    (window, logins)
}

/// Away from home nothing answers: the dialog says so once and offers to import the router's
/// WireGuard config, and once imported, signs in to the machines again through it.
#[gtk::test]
fn a_device_away_imports_a_wireguard_config_and_signs_in_through_it() {
    use herder_client_core::{FleetLink, FleetMachine, FleetPerson};
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let logins: Logins = Rc::default();
    let imported: Imported = Rc::default();
    window.set_ops(Rc::new(FakeOps(Rc::clone(&logins), Rc::clone(&imported))));
    window.show_machines(&two_hubs());
    window.root().present();
    let machine = |name: &str, host: &str, fingerprint: &str| FleetMachine {
        name: Some(name.to_owned()),
        ..FleetMachine::at(vec![host.to_owned()], fingerprint.repeat(64))
    };
    let link = FleetLink {
        person: FleetPerson {
            name: "Robin".to_owned(),
            passkeys: vec!["cHJvYmU".to_owned()],
        },
        machines: vec![
            machine("home-hub", "10.99.0.5:7447", "a"),
            machine("devbox", "10.99.0.9:7447", "b"),
        ],
    };
    window.open_link(&link.to_string());
    until("the add-machine dialog", || {
        settle(Duration::from_millis(10));
        has(&window.window_texts(), "Add machine")
    });
    window.respond("sign-in");
    until("the import offered", || {
        settle(Duration::from_millis(10));
        let dialogs: Vec<adw::AlertDialog> = all_in(&window);
        dialogs.iter().any(|d| d.has_response("wireguard"))
    });
    assert!(
        has(
            &window.window_texts(),
            "This computer can’t reach your machines. Join the Wi-Fi they’re on, or import your \
             router’s WireGuard config."
        ),
        "{:?}",
        window.window_texts()
    );
    assert_eq!(logins.borrow().len(), 2);

    window.respond("wireguard");
    settle(Duration::from_millis(50));
    let views: Vec<gtk::TextView> = all_in(&window);
    views
        .last()
        .expect("the config's text")
        .buffer()
        .set_text("[Interface]\n[Peer]\n");
    let buttons: Vec<gtk::Button> = all_in(&window);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Import"))
        .expect("Import")
        .emit_clicked();
    until("the sign-in again, through the tunnel", || {
        settle(Duration::from_millis(10));
        window
            .window_texts()
            .iter()
            .any(|text| text.contains("K7Q-4PD"))
    });
    assert_eq!(*imported.borrow(), ["WireGuard"]);
    assert_eq!(
        logins.borrow().len(),
        3,
        "both again, the first waiting on its code"
    );
}

#[gtk::test]
fn a_fleet_link_signs_in_to_its_hub_through_the_pass_it_carries() {
    let (window, logins) = joining_with_pass();
    // The hub first, with its pass, so log_in reaches it away from home.
    let first = logins.borrow()[0].clone();
    assert_eq!(first, link_with_pass().machines[0]);
    assert!(first.pass.is_some());
    assert!(
        window
            .window_texts()
            .iter()
            .any(|text| text.contains("Approve this device to sign in to home-hub")),
        "{:?}",
        window.window_texts()
    );
}

/// A test's window starts with no machine an earlier test's sign-in left, as tests share a
/// process under `cargo test`.
#[gtk::test]
fn a_new_window_lists_no_sign_in_an_earlier_test_left() {
    adw::init().expect("libadwaita initializes");
    let left = herder_client_core::FleetMachine {
        name: Some("home-hub".to_owned()),
        ..herder_client_core::FleetMachine::at(vec!["10.0.9.8:7447".to_owned()], "aa".repeat(32))
    };
    crate::machines::Left::here().keep(&[left], &[]);
    let window = MainWindow::new(None);
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    window.show_machines(&two_hubs());
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    settle(Duration::from_millis(50));
    let texts = window.hub_texts();
    assert!(!has(&texts, "Not signed in"), "{texts:?}");
}

/// A machine the hub lists that this device isn't signed in to shows on Overview too, with
/// its Sign in, not only under Machines.
#[gtk::test]
fn hub_overview_shows_a_machine_this_device_is_not_signed_in_to() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    let mut machines = two_hubs();
    let kiosk: herder_protocol::FleetHost = serde_json::from_value(serde_json::json!({
        "host_id": "kiosk", "host_name": "kiosk", "online": true,
        "last_seen": "2026-11-01T00:00:00Z", "fingerprint": "ef".repeat(32),
        "addresses": ["10.0.9.9:7447"],
    }))
    .expect("a host");
    machines[0].hosts.push(kiosk);
    window.show_machines(&machines);
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    settle(Duration::from_millis(50));
    let texts = window.hub_texts();
    let at = |wanted: &str| {
        texts
            .iter()
            .position(|text| text == wanted)
            .unwrap_or_else(|| panic!("{wanted} in {texts:?}"))
    };
    assert!(
        at("Not signed in") < at("kiosk") && at("kiosk") < at("Hubs"),
        "{texts:?}"
    );
    assert!(has(&texts, "Sign in"), "{texts:?}");
}

#[gtk::test]
fn hub_hangs_each_hubs_machines_under_it_with_its_remote_access() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&asked);
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        log.borrow_mut().push((host_id.clone(), command));
        Box::pin(async move {
            if host_id == HostId::new("office-hub") {
                return Err("unsupported: get_remote_access".to_owned());
            }
            let remote_access = serde_json::from_value(serde_json::json!({
                "wireguard": { "endpoint": "home.example.net:51900", "enrolled": false },
                "tunnel": { "url": "wss://hub.example.com", "state": "up" },
            }))
            .expect("remote access");
            Ok(CommandResult::RemoteAccess {
                remote_access: Box::new(remote_access),
            })
        })
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    window.show_machines(&two_hubs());
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    let card = "home-hub · Set to work from anywhere through herder’s VPN";
    until("the hubs' remote access", || {
        settle(Duration::from_millis(10));
        has(&window.hub_texts(), card)
    });
    let in_order = |order: &[&str]| {
        let texts = window.hub_texts();
        let at = |wanted: &str| {
            texts
                .iter()
                .position(|text| text == wanted)
                .unwrap_or_else(|| panic!("{wanted} in {texts:?}"))
        };
        let places: Vec<usize> = order.iter().map(|wanted| at(wanted)).collect();
        assert!(places.is_sorted(), "{order:?} in order in {texts:?}");
    };
    // Overview: each hub, what Hub holds, then a Remote access card per hub.
    in_order(&[
        "Hubs",
        "home-hub",
        "office-hub",
        "In your hubs",
        "Machines",
        "Remote access",
        card,
        "office-hub · Works only at home",
    ]);
    // Machines: each hub, then the machines that sync to it, then the others.
    window.hub_section_for_test(crate::hub::Section::Machines);
    settle(Duration::from_millis(20));
    in_order(&[
        "Hub and machines",
        "home-hub",
        "devbox",
        "laptop",
        "office-hub",
        "studio",
        "Other machines",
        "spare",
    ]);
    assert!(!has(&window.hub_texts(), "Remote access"));
    assert!(!has(&window.hub_texts(), "Not signed in"));
    let texts = window.hub_texts();
    for wanted in [
        "Connected\nReachable on its network only\nKeeps session copies, secrets and provider logins",
        "On another network",
        "These don’t sync to the hub. An owner turns it on from the machine’s page.",
    ] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    // Both hubs were asked.
    let hubs: Vec<HostId> = asked
        .borrow()
        .iter()
        .map(|(host, _)| host.clone())
        .collect();
    assert!(hubs.contains(&HostId::new("home-hub")) && hubs.contains(&HostId::new("office-hub")));

    // The card, on Overview, opens the hub's page, titled with its name among several hubs;
    // the owned hub offers to turn its WireGuard off, the other says why it cannot say.
    window.hub_section_for_test(crate::hub::Section::Overview);
    settle(Duration::from_millis(20));
    let open = |name: &str| {
        window.hub_pop_to_root_for_test();
        window
            .hub_rows()
            .into_iter()
            .find(|row| row.title().starts_with(&format!("{name} · ")))
            .expect("the card")
            .emit_activate();
        settle(Duration::from_millis(50));
    };
    open("office-hub");
    let texts = window.hub_texts();
    for wanted in [
        "Remote access · office-hub",
        "The hub’s herder is too old for this. Update it from Hub › Updates.",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    open("home-hub");
    let texts = window.hub_texts();
    for wanted in [
        "Remote access · home-hub",
        "On · not joined yet",
        "This device joins it on its next connection",
        "home.example.net:51900",
        "hub.example.com",
        "Turn off on hub…",
        "Change…",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }

    // A machine's row, under Machines, opens its page.
    window.hub_pop_to_root_for_test();
    window.hub_section_for_test(crate::hub::Section::Machines);
    settle(Duration::from_millis(20));
    let devbox = window
        .hub_rows()
        .into_iter()
        .find(|row| row.title() == "devbox")
        .expect("devbox's row");
    devbox.emit_activate();
    settle(Duration::from_millis(50));
    assert!(has(&window.hub_texts(), "127.0.0.1:7447"));
}

#[gtk::test]
fn an_owner_whose_machines_work_only_at_home_turns_on_herders_vpn_in_three_steps() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    let on: Rc<RefCell<Option<serde_json::Value>>> = Rc::default();
    window.set_sender(Rc::new(move |_: HostId, command: CommandBody| {
        log.borrow_mut().push(command.clone());
        // Nothing for outside until herder's VPN is turned on.
        if let CommandBody::SetRemoteAccess { settings } = &command {
            *on.borrow_mut() = Some(serde_json::json!({
                "settings": settings,
                "wireguard": { "endpoint": "203.0.113.7:51900", "enrolled": true },
            }));
        }
        let offer = on.borrow().clone().unwrap_or_else(|| serde_json::json!({}));
        Box::pin(async move {
            Ok(CommandResult::RemoteAccess {
                remote_access: serde_json::from_value(offer).expect("remote access"),
            })
        })
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    let mut fleet = two_hubs();
    fleet[0].addresses = vec!["172.20.40.200:7448".to_owned()];
    fleet.remove(1);
    window.show_machines(&fleet);
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    until("the card", || {
        settle(Duration::from_millis(10));
        has(&window.hub_texts(), "Your machines work only at home")
    });
    assert!(has(&window.hub_texts(), "Works only at home"));
    // The router's VPN comes first: its config, from a file or its text.
    let buttons: Vec<gtk::Button> = all_in(&window);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("File or text…"))
        .expect("File or text…")
        .emit_clicked();
    settle(Duration::from_millis(20));
    let import = top_dialog(&window);
    assert!(has(
        &dialog_texts(&import),
        "Optional; it names the config in this list."
    ));
    import.force_close();
    settle(Duration::from_millis(20));
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Or run herder’s own VPN on the hub…"))
        .expect("herder’s own VPN")
        .emit_clicked();
    settle(Duration::from_millis(20));
    let dialog = top_dialog(&window);
    let texts = dialog_texts(&dialog);
    assert!(
        has(
            &texts,
            "On your router, forward UDP port 51900 to 172.20.40.200, home-hub’s home address. A \
             hub in Kubernetes takes it on its Service."
        ),
        "{texts:?}"
    );
    let turn = {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(dialog.upcast_ref(), &mut buttons);
        buttons
            .into_iter()
            .find(|b| b.label().as_deref() == Some("Turn on"))
            .expect("Turn on")
    };
    assert!(!turn.is_sensitive());
    let address = entry(
        &dialog,
        "Public IP or name, as 203.0.113.7 or home.example.net",
    );
    // An address the provider shares can't be forwarded to: Cloudflare can.
    address.set_text("100.72.1.9");
    assert!(!turn.is_sensitive());
    assert!(has(
        &dialog_texts(&dialog),
        "Your internet provider shares this address"
    ));
    address.set_text("203.0.113.7");
    assert!(turn.is_sensitive());
    turn.emit_clicked();
    until("herder’s VPN on", || {
        settle(Duration::from_millis(10));
        has(&dialog_texts(&dialog), "herder’s VPN is on")
    });
    let set = sent
        .borrow()
        .iter()
        .find_map(|command| match command {
            CommandBody::SetRemoteAccess { settings } => settings.wireguard.clone(),
            _ => None,
        })
        .expect("set");
    assert_eq!(
        (set.port, set.endpoint.as_str()),
        (51900, "203.0.113.7:51900")
    );
    // This device joins it on its own; the card is gone.
    assert!(!has(&window.hub_texts(), "Your machines work only at home"));
}

/// `studio`, which runs the trash-can bot, and `laptop`, whose session came from a bot but
/// which is offline.
fn bot_fleet() -> Vec<herder_client_core::Machine> {
    use crate::lists::tests::{head, machine, project};
    let mut studio = machine("studio", "studio", Vec::new());
    studio.projects = vec![project("github.com/acme/api", "api")];
    let from_bot = herder_protocol::SessionHead {
        origin: Some(
            serde_json::from_value(serde_json::json!({
                "bot_id": "ops", "kind": "telegram", "by": "Sam", "place": { "type": "direct" },
            }))
            .expect("an origin"),
        ),
        ..head("s-ops", None)
    };
    let mut laptop = machine("laptop", "laptop", vec![from_bot]);
    laptop.connection = herder_client_core::ConnectionState::Disconnected {
        error: "asleep".to_owned(),
    };
    vec![studio, laptop]
}

fn trash_can() -> herder_protocol::Bot {
    serde_json::from_value(serde_json::json!({
        "bot_id": "trash-can", "kind": "slack", "name": "trash-can",
        "token": "bot-trash-can/BOT_TOKEN", "app_token": "bot-trash-can/APP_TOKEN",
        "allow": [
            { "external_user_id": "U04SAM0001", "display_name": "Sam", "dm": true,
              "channels": true, "approve": true, "notify": false, "owner": true },
            { "external_user_id": "U04ALEX002", "display_name": "Alex", "dm": true,
              "channels": true },
        ],
        "defaults": { "project_id": "github.com/acme/api" },
    }))
    .expect("a bot")
}

#[gtk::test]
fn integrations_lists_the_machines_bots_then_the_catalog() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id: HostId, command: CommandBody| {
        log.borrow_mut().push((host_id, command.clone()));
        Box::pin(async move {
            Ok(match command {
                CommandBody::ListBots => CommandResult::Bots {
                    bots: vec![trash_can()],
                },
                CommandBody::GetBotStatus => CommandResult::BotStatus {
                    bots: vec![
                        serde_json::from_value(serde_json::json!({
                            "bot_id": "trash-can", "state": "connected",
                        }))
                        .expect("a status"),
                    ],
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    window.show_machines(&bot_fleet());
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    until("the bots", || {
        has(&window.integrations_texts(), "1 workspace · Connected")
    });
    // One row each for Slack, Telegram, web artifacts, Scheduled jobs, Basecamp, Jira and the
    // personal agent, whatever number of bots; the eight others are named on one coming-soon line.
    let texts = window.integrations_texts();
    for wanted in [
        "Slack",
        "1 workspace · Connected",
        "Telegram",
        "1 bot",
        "Web artifacts",
        "Needs a hub",
    ] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    assert!(!has(&texts, "trash-can"), "a bot's own row: {texts:?}");
    assert!(!has(&texts, "Installed") && !has(&texts, "Available"));
    assert_eq!(
        texts.iter().filter(|text| *text == "Coming soon").count(),
        1
    );
    assert!(texts.iter().any(|text| text.starts_with("GitHub, Linear")));
    let rows = window.integrations_rows();
    assert_eq!(rows.len(), 7, "one row per integration");
    assert!(window.integrations_row("GitHub").is_none());

    // Telegram's page lists the bot this device can't manage, which does not open.
    window
        .integrations_row("Telegram")
        .expect("Telegram's row")
        .emit_activate();
    settle(Duration::from_millis(50));
    let ops = window.integrations_row("ops").expect("the ops bot's row");
    assert!(!ops.is_activatable());
    assert!(has(&window.integrations_texts(), "laptop is offline."));
    window.integrations_pop_for_test();
    settle(Duration::from_millis(50));

    // Slack's page lists trash-can, with Add.
    window
        .integrations_row("Slack")
        .expect("Slack's row")
        .emit_activate();
    settle(Duration::from_millis(50));
    let texts = window.integrations_texts();
    for wanted in ["trash-can", "studio · 2 people", "Connected", "Add"] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    let rows = window.integrations_rows();

    // Tapping the bot opens its settings; a role picked applies to the machine.
    rows.iter()
        .find(|row| row.title() == "trash-can")
        .expect("the bot's row")
        .emit_activate();
    settle(Duration::from_millis(50));
    let texts = window.integrations_texts();
    for wanted in [
        "People",
        "Sam",
        "Alex",
        "New threads",
        "Project",
        "api",
        "Remove bot",
    ] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    let mut picks: Vec<gtk::DropDown> = Vec::new();
    for row in window.integrations_rows() {
        crate::window::find_all_for_test(row.upcast_ref(), &mut picks);
    }
    // Alex is a driver; make them an approver.
    let alex = picks
        .iter()
        .find(|pick| {
            pick.tooltip_text()
                .is_some_and(|tip| tip.starts_with("Role of Alex\n"))
        })
        .expect("Alex's role");
    assert_eq!(alex.selected(), 0);
    sent.borrow_mut().clear();
    alex.set_selected(2);
    settle(Duration::from_millis(50));
    let put = sent
        .borrow()
        .iter()
        .find_map(|(host, command)| match command {
            CommandBody::PutBot { bot } if host == &HostId::new("studio") => Some(bot.clone()),
            _ => None,
        })
        .expect("the bot put");
    let alex = &put.allow[1];
    assert!(alex.dm && alex.channels && alex.approve && !alex.owner);

    // People's one action, Add…, sits on its header and asks for the person.
    let mut buttons: Vec<gtk::Button> = Vec::new();
    for row in window.integrations_rows() {
        if let Some(group) = row.ancestor(adw::PreferencesGroup::static_type()) {
            crate::window::find_all_for_test(&group, &mut buttons);
        }
    }
    buttons
        .iter()
        .find(|button| button.tooltip_text().as_deref() == Some("Add person"))
        .expect("People's Add…")
        .emit_clicked();
    settle(Duration::from_millis(50));
    let ask = top_dialog(&window)
        .downcast::<adw::AlertDialog>()
        .expect("the add-person dialog");
    assert_eq!(ask.heading().as_deref(), Some("Add person"));
    entry(&ask, "Member ID").set_text("u04jo0004");
    entry(&ask, "Name").set_text("Jo");
    sent.borrow_mut().clear();
    ask.emit_by_name_with_details::<()>("response", glib::Quark::from_str("add"), &[&"add"]);
    settle(Duration::from_millis(50));
    assert!(sent.borrow().iter().any(|(_, command)| matches!(
        command,
        CommandBody::PutBot { bot } if bot.allow.iter().any(|u| u.external_user_id == "U04JO0004" && u.display_name == "Jo")
    )));
}

/// A machine's settings as a daemon sends them: `mcp_servers` and `public_addresses` as given.
pub fn settings(
    mcp_servers: Vec<herder_protocol::McpServerSettings>,
    public_addresses: Vec<String>,
) -> herder_protocol::DaemonSettings {
    serde_json::from_value(serde_json::json!({
        "listen": ["0.0.0.0:7447"],
        "public_addresses": public_addresses,
        "log": { "level": "info", "format": "pretty" },
        "binaries": [],
        "failover": { "pin": false },
        "titles": { "enabled": true },
        "resources": {
            "memory_max_percent": 50, "memory_high_percent": 75, "cpu_weight": 100,
            "child_cpu_weight": 100, "nice": 0, "min_memory_available_mib": 1024,
            "max_memory_pressure": 30, "max_load_percent": 150,
        },
        "projects": { "dir": "~/Projects", "exclude": [], "setup_timeout_secs": 900 },
        "backup": { "attachments": true, "attachments_cap": 1073741824, "archive_retention_days": 30 },
        "mcp_servers": mcp_servers,
    }))
    .expect("daemon settings")
}

/// `devbox`, an owned machine linked to `home-hub`, as a machine page shows it: its
/// resources, version and round trips.
fn page_fleet() -> Vec<herder_client_core::Machine> {
    let mut fleet = two_hubs();
    let devbox = fleet
        .iter_mut()
        .find(|m| m.name == "devbox")
        .expect("devbox");
    devbox.address = Some("devbox.tail1234.ts.net:7447".to_owned());
    devbox.addresses = vec![
        "devbox.tail1234.ts.net:7447".to_owned(),
        "192.168.1.20:7447".to_owned(),
    ];
    devbox.herder_version = Some("0.27.4".to_owned());
    devbox.quality.last_rtt_ms = Some(38);
    devbox.quality.average_rtt_ms = Some(41);
    devbox.quality.min_rtt_ms = Some(30);
    devbox.quality.max_rtt_ms = Some(52);
    devbox.resources = Some(
        serde_json::from_value(serde_json::json!({
            "cpu_cores": 8, "cpu_percent": 12.0, "load_1m": 0.8,
            "memory_total_bytes": 17179869184_u64, "memory_available_bytes": 8589934592_u64,
            "running_turns": 2, "max_turns": 4, "waiting_turns": 1,
        }))
        .expect("resources"),
    );
    fleet
}

/// What a machine page asks: devbox's settings, its link to home-hub, and home-hub's sets.
fn page_answers(command: &CommandBody) -> Result<CommandResult, String> {
    let github: herder_protocol::McpServerSettings = serde_json::from_value(serde_json::json!({
        "name": "github", "enabled": true,
        "transport": { "type": "stdio", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
    }))
    .expect("a server");
    Ok(match command {
        CommandBody::GetSettings | CommandBody::SetSettings { .. } => CommandResult::Settings {
            settings: Box::new(match command {
                CommandBody::SetSettings { settings } => (**settings).clone(),
                _ => settings(vec![github], vec!["home.example.net:7447".to_owned()]),
            }),
            restart_required: false,
            data_dir: "/var/lib/herder".to_owned(),
            is_hub: false,
        },
        CommandBody::GetHubLink => CommandResult::HubLink {
            is_hub: false,
            hub: Some(herder_protocol::LinkedHub {
                address: "127.0.0.1:7447".to_owned(),
                fingerprint: "ab".repeat(32),
                backup: true,
                secrets: true,
                cliproxyapi: None,
            }),
            volume: None,
            local_hub: false,
        },
        CommandBody::GetHubWork => CommandResult::HubWork {
            settings: herder_protocol::HubWorkSettings {
                max_permission: PermissionMode::FullAccess,
                always_on: true,
            },
        },
        CommandBody::SetHubWork { settings } => CommandResult::HubWork {
            settings: *settings,
        },
        CommandBody::ListSecrets => CommandResult::Secrets {
            sets: vec![
                herder_protocol::SecretSet {
                    name: "prod".to_owned(),
                    hosts: vec![HostId::new("devbox")],
                    host_use: Vec::new(),
                },
                herder_protocol::SecretSet {
                    name: "ci".to_owned(),
                    hosts: Vec::new(),
                    host_use: Vec::new(),
                },
            ],
            secrets: Vec::new(),
        },
        _ => CommandResult::Applied,
    })
}

#[gtk::test]
fn a_machine_page_sets_its_highest_permission_for_hub_work() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent: Rc<RefCell<Vec<(HostId, CommandBody)>>> = Rc::default();
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        log.borrow_mut().push((host_id, command.clone()));
        Box::pin(async move { page_answers(&command) })
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    window.show_machines(&page_fleet());
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    window.open_machine(&HostId::new("devbox"));
    let row = |title: &str| {
        let mut rows: Vec<adw::PreferencesRow> = Vec::new();
        for row in window.hub_rows() {
            crate::window::find_all_for_test(row.upcast_ref(), &mut rows);
        }
        rows.into_iter().find(|row| row.title() == title)
    };
    until("the hub work", || {
        row("Highest permission for hub work").is_some_and(|r| r.is::<adw::ComboRow>())
    });
    assert!(
        row("Run work from hub").is_none(),
        "which machines take work is their 24/7 mark"
    );
    assert!(has(&window.hub_texts(), "Hub work"));
    assert!(sent.borrow().iter().any(|(host, command)| {
        host == &HostId::new("devbox") && *command == CommandBody::GetHubWork
    }));
    let set = |sent: &[(HostId, CommandBody)]| {
        sent.iter().rev().find_map(|(host, command)| match command {
            CommandBody::SetHubWork { settings } if host == &HostId::new("devbox") => {
                Some(*settings)
            }
            _ => None,
        })
    };

    let cap: adw::ComboRow = row("Highest permission for hub work")
        .unwrap()
        .downcast()
        .unwrap();
    assert_eq!(cap.selected(), 3, "full access, as the machine has it");
    cap.set_selected(2);
    until("the cap sent", || set(&sent.borrow()).is_some());
    assert_eq!(
        set(&sent.borrow()),
        Some(herder_protocol::HubWorkSettings {
            max_permission: PermissionMode::AutoEdit,
            always_on: true,
        }),
        "the cap keeps the machine's 24/7 mark"
    );

    // The 24/7 switch, next to the cap, keeps the cap.
    until("the cap taken", || {
        settle(Duration::from_millis(10));
        row("Highest permission for hub work")
            .and_then(|r| r.downcast::<adw::ComboRow>().ok())
            .is_some_and(|cap| cap.selected() == 2)
    });
    let always_on: adw::SwitchRow = row("24/7").unwrap().downcast().unwrap();
    assert!(always_on.is_active(), "marked, as the machine has it");
    always_on.set_active(false);
    until("the mark sent", || {
        set(&sent.borrow()).is_some_and(|settings| !settings.always_on)
    });
    assert_eq!(
        set(&sent.borrow()),
        Some(herder_protocol::HubWorkSettings {
            max_permission: PermissionMode::AutoEdit,
            always_on: false,
        })
    );
}

#[gtk::test]
fn a_machine_page_shows_its_sections_and_sends_their_changes() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent: Rc<RefCell<Vec<(HostId, CommandBody)>>> = Rc::default();
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        log.borrow_mut().push((host_id, command.clone()));
        Box::pin(async move { page_answers(&command) })
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    let fleet = page_fleet();
    window.show_machines(&fleet);
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    window.open_machine(&HostId::new("devbox"));
    until("the machine's answers", || {
        has(&window.hub_texts(), "1 set granted to this machine")
    });
    let texts = window.hub_texts();
    for wanted in [
        "MCP servers",
        "github",
        "npx -y @modelcontextprotocol/server-github",
        "Capacity",
        "Turns at once",
        "16 GB, 8 cores · about 6 fit",
        "1 waiting",
        "Backup",
        "Back up sessions",
        "Secrets",
        "Linked to home-hub",
        "Connected to hub · Backup status unavailable",
        "Fetch secrets from home-hub",
        "Public addresses",
        "home.example.net:7447",
        "Connection",
        "Route",
        "Tailscale · WebSocket",
        "38 ms · 41 ms on average",
        "Name on this device",
        "Addresses",
        "Connected through devbox.tail1234.ts.net:7447",
        "Fast: 41 ms on average",
        "herder",
        "0.27.4",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // Linked to the hub this device pairs with, by its fingerprint.
    assert!(
        texts.iter().any(|t| t.starts_with("Linked to ")),
        "{texts:?}"
    );

    // The server's switch turns it off on the machine, from what the machine has then.
    sent.borrow_mut().clear();
    let mut switches: Vec<gtk::Switch> = Vec::new();
    for row in window.hub_rows() {
        crate::window::find_all_for_test(row.upcast_ref(), &mut switches);
    }
    let github = switches
        .iter()
        .find(|s| s.tooltip_text().as_deref() == Some("github enabled"))
        .expect("github's switch");
    github.set_active(false);
    until("the change", || {
        sent.borrow()
            .iter()
            .any(|(_, c)| matches!(c, CommandBody::SetSettings { .. }))
    });
    let saved = sent
        .borrow()
        .iter()
        .find_map(|(host, command)| match command {
            CommandBody::SetSettings { settings } if host == &HostId::new("devbox") => {
                Some(settings.mcp_servers.clone())
            }
            _ => None,
        })
        .expect("the servers saved");
    assert_eq!(saved.len(), 1);
    assert!(!saved[0].enabled);

    // The turn limit is sent as it is picked.
    sent.borrow_mut().clear();
    let mut spins: Vec<gtk::SpinButton> = Vec::new();
    for row in window.hub_rows() {
        crate::window::find_all_for_test(row.upcast_ref(), &mut spins);
    }
    spins.first().expect("the turn limit").set_value(6.0);
    until("the limit", || {
        sent.borrow()
            .iter()
            .any(|(_, c)| matches!(c, CommandBody::SetResourceLimits { max_turns: 6 }))
    });
}

/// The dialog of type `D` the window shows.
fn shown_dialog<D: IsA<gtk::Widget>>(window: &MainWindow) -> D {
    let mut found: Vec<D> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut found);
    found.pop().expect("the dialog")
}

/// The keys the cheat sheet shows, as `(title, key)`.
fn cheat_sheet_keys(window: &MainWindow) -> Vec<(String, String)> {
    window.act("win.cheat-sheet");
    let sheet: adw::Dialog = shown_dialog(window);
    assert_eq!(sheet.title(), "Keyboard shortcuts");
    let mut caps: Vec<gtk::ShortcutLabel> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut caps);
    let keys = caps
        .iter()
        .map(|caps| {
            let row = caps.parent().expect("its row");
            let title = row
                .first_child()
                .and_downcast::<gtk::Label>()
                .expect("its title");
            (
                title.label().to_string(),
                caps.accelerator()
                    .map(|key| key.to_string())
                    .unwrap_or_default(),
            )
        })
        .collect();
    sheet.close();
    keys
}

#[gtk::test]
fn the_cheat_sheet_lists_every_shortcut_by_group_with_its_key() {
    let (window, _) = open("idle");
    window.present();
    let keys = cheat_sheet_keys(&window);
    let key = |title: &str| {
        keys.iter()
            .find(|(each, _)| each == title)
            .map(|(_, key)| key.as_str())
    };
    assert_eq!(key("New session"), Some("<Control>n"));
    assert_eq!(key("Reconnect"), Some("<Control>r"));
    assert_eq!(key("Keyboard shortcuts"), Some("<Control>slash"));
    assert_eq!(
        key("Collapse or expand the sidebar"),
        Some("<Shift><Control>backslash")
    );
    assert_eq!(key("Sessions"), Some("<Control>1"));
    assert_eq!(key("Integrations"), Some("<Control>4"));
    assert_eq!(key("Send"), Some("Return"));
    assert_eq!(key("New line"), Some("<Shift>Return"));

    window.act("win.cheat-sheet");
    let texts = window.window_texts();
    for heading in [
        "General",
        "View",
        "Go",
        "Composer",
        "Change them in Settings (Ctrl+,)",
    ] {
        assert!(has(&texts, heading), "{heading} in {texts:?}");
    }
}

#[gtk::test]
fn settings_rebinds_clears_resets_and_refuses_a_key_another_has() {
    use glib::translate::IntoGlib;

    let (window, _) = open("idle");
    window.present();
    window.act("win.settings");
    let settings: adw::PreferencesDialog = shown_dialog(&window);
    let row_buttons = |title: &str| {
        let mut rows: Vec<adw::ActionRow> = Vec::new();
        crate::window::find_all_for_test(settings.upcast_ref(), &mut rows);
        let row = rows
            .into_iter()
            .find(|row| row.title() == title)
            .expect("the shortcut's row");
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
        // The recorder, Clear and the reset.
        (buttons[0].clone(), buttons[1].clone(), buttons[2].clone())
    };
    let press = |key: gdk::Key, modifiers: gdk::ModifierType| {
        let keys = settings
            .observe_controllers()
            .into_iter()
            .filter_map(|controller| controller.ok().and_downcast::<gtk::EventControllerKey>())
            .next_back()
            .expect("the recorder's keys");
        keys.emit_by_name::<bool>("key-pressed", &[&key.into_glib(), &0u32, &modifiers]);
    };
    let restore = || {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(settings.upcast_ref(), &mut buttons);
        buttons
            .into_iter()
            .find(|button| button.label().as_deref() == Some("Restore defaults"))
            .expect("Restore defaults")
    };
    let (record, _, reset) = row_buttons("Reconnect");
    assert!(!reset.is_sensitive());
    assert!(!restore().is_sensitive());

    // Ctrl+N is New Session's: refused, saying so.
    record.emit_clicked();
    assert_eq!(record.label().as_deref(), Some("Press shortcut"));
    press(gdk::Key::n, gdk::ModifierType::CONTROL_MASK);
    assert!(
        has(
            &window.window_texts(),
            "Ctrl+N is New session’s. Change that one first."
        ),
        "{:?}",
        window.window_texts()
    );

    // Ctrl+Shift+R is free: Reconnect has it now, in the cheat sheet too.
    record.emit_clicked();
    press(gdk::Key::Control_L, gdk::ModifierType::CONTROL_MASK);
    press(
        gdk::Key::R,
        gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
    );
    assert!(reset.is_sensitive());
    assert!(restore().is_sensitive());
    settings.close();
    let keys = cheat_sheet_keys(&window);
    assert!(keys.contains(&("Reconnect".to_owned(), "<Shift><Control>r".to_owned())));

    window.act("win.settings");
    let settings: adw::PreferencesDialog = shown_dialog(&window);
    let mut rows: Vec<adw::ActionRow> = Vec::new();
    crate::window::find_all_for_test(settings.upcast_ref(), &mut rows);
    let mut buttons: Vec<gtk::Button> = Vec::new();
    let hub = rows
        .iter()
        .find(|row| row.title() == "Hub")
        .expect("Hub's row");
    crate::window::find_all_for_test(hub.upcast_ref(), &mut buttons);
    // Clear: Hub has no key, and its recorder offers to record one.
    buttons[1].emit_clicked();
    assert_eq!(buttons[0].label().as_deref(), Some("Record shortcut"));
    assert!(!buttons[1].is_sensitive());
    settings.close();
    assert!(cheat_sheet_keys(&window).contains(&("Hub".to_owned(), String::new())));

    // Reset puts Reconnect back; Restore defaults puts back the rest.
    window.act("win.settings");
    let settings: adw::PreferencesDialog = shown_dialog(&window);
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(settings.upcast_ref(), &mut buttons);
    let mut rows: Vec<adw::ActionRow> = Vec::new();
    crate::window::find_all_for_test(settings.upcast_ref(), &mut rows);
    let reconnect = rows
        .iter()
        .find(|row| row.title() == "Reconnect")
        .expect("its row");
    let mut its: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(reconnect.upcast_ref(), &mut its);
    its[2].emit_clicked();
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Restore defaults"))
        .expect("Restore defaults")
        .emit_clicked();
    settings.close();
    let keys = cheat_sheet_keys(&window);
    assert!(keys.contains(&("Reconnect".to_owned(), "<Control>r".to_owned())));
    assert!(keys.contains(&("Hub".to_owned(), "<Control>3".to_owned())));
}

#[gtk::test]
fn the_go_and_view_shortcuts_pick_their_section_and_fold_the_sidebar() {
    let (window, _) = open("idle");
    window.act("win.go-hub");
    assert_eq!(window.main_page(), "hub");
    window.act("win.go-chats");
    assert_eq!(window.main_page(), "tasks");
    assert_eq!(window.list_title().0, "Chats");
    window.act("win.go-board");
    assert_eq!(window.list_title().0, "Sessions");
    let shown = window.shows_sidebar();
    window.act("win.toggle-sidebar");
    assert_eq!(window.shows_sidebar(), !shown);
}

/// The commands a window sent, with their machines.
pub(crate) type Sent = Rc<RefCell<Vec<(HostId, CommandBody)>>>;

/// A window over the skills fleet, and the commands it sends with their machines.
fn skills_window() -> (MainWindow, Sent) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id, command| {
        log.borrow_mut().push((host_id, command));
        Box::pin(async { Ok(CommandResult::Applied) })
    }));
    window.show_machines(&crate::screenshots::skills_fleet());
    window.root().present();
    (window, sent)
}

/// The dialog the window shows on top.
fn top_dialog(window: &MainWindow) -> adw::Dialog {
    let mut found: Vec<adw::Dialog> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut found);
    found.pop().expect("the dialog")
}

/// The entry row titled `title` in `widget`.
fn entry(widget: &impl IsA<gtk::Widget>, title: &str) -> adw::EntryRow {
    let mut rows: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(widget.upcast_ref(), &mut rows);
    rows.into_iter()
        .find(|row| row.title() == title)
        .unwrap_or_else(|| panic!("no entry {title}"))
}

#[gtk::test]
fn skills_lists_the_library_and_its_switches_and_writes_through_the_sheets() {
    let (window, sent) = skills_window();
    window.pick_for_test(crate::lists::Section::Skills);
    let skills = window.skills();
    assert_eq!(
        skills.tab_titles(),
        ["Library 2", "Accounts 1", "Projects 1"]
    );
    // What a tab is for is behind the info button, which follows the shown tab.
    let about = |tab: crate::skills::Tab| {
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut buttons);
        buttons
            .iter()
            .any(|b| b.tooltip_text().as_deref() == Some(tab.about()))
    };
    assert!(about(crate::skills::Tab::Library));
    let account = skills.rows(crate::skills::Tab::Account);
    let page = account.first().expect("an account skill");
    let stack = page
        .ancestor(gtk::Stack::static_type())
        .and_downcast::<gtk::Stack>()
        .expect("the tabs");
    let shown = page
        .ancestor(adw::PreferencesPage::static_type())
        .expect("the account tab");
    stack.set_visible_child(&shown);
    assert!(about(crate::skills::Tab::Account) && !about(crate::skills::Tab::Library));
    stack.set_visible_child_name("library");
    let texts = skills.texts();
    assert!(!has(&texts, crate::skills::Tab::Library.about()));
    for wanted in [
        "review-pr",
        "Review a pull request for bugs and style",
        "Claude, Codex",
        "Synced through your hub",
        "Every machine linked to your hub",
        "pdf",
        "Claude (work) · devbox",
        "release-notes",
        ".claude/skills/release-notes",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // A long name and the status wrap in a narrow window rather than being cut.
    let mut labels: Vec<gtk::Label> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut labels);
    let status = labels
        .iter()
        .find(|label| label.label().contains("in library"))
        .expect("the status line");
    assert!(status.wraps() && status.ellipsize() == gtk::pango::EllipsizeMode::None);
    let skill = skills
        .rows(crate::skills::Tab::Library)
        .into_iter()
        .find_map(|row| row.downcast::<adw::ExpanderRow>().ok())
        .expect("a skill row");
    assert_eq!(skill.title_lines(), 3);

    // review-pr's one switch turns it off on every machine, sent to one of them only.
    let rows = skills.rows(crate::skills::Tab::Library);
    assert!(
        !rows
            .iter()
            .any(|row| row.title() == "laptop" || row.title() == "devbox"),
        "no switch per machine on the hub's library"
    );
    let switch = rows
        .iter()
        .filter_map(|row| row.clone().downcast::<adw::SwitchRow>().ok())
        .find(|row| {
            row.title() == "Every machine linked to your hub"
                && row
                    .parent()
                    .and_then(|p| p.ancestor(adw::ExpanderRow::static_type()))
                    .and_downcast::<adw::ExpanderRow>()
                    .is_some_and(|e| e.title() == "review-pr")
        })
        .expect("review-pr's switch");
    assert!(switch.is_active());
    switch.set_active(false);
    until("the switch is sent", || !sent.borrow().is_empty());
    settle(Duration::from_millis(50));
    assert_eq!(
        *sent.borrow(),
        [(
            HostId::new("devbox"),
            CommandBody::SetSkillEnabled {
                name: "review-pr".to_owned(),
                enabled: false
            }
        )]
    );

    // New Skill writes a SKILL.md through devbox, which the hub gives laptop.
    let (import, new_skill) = skills.header_buttons();
    assert!(import.is_visible() && new_skill.is_visible());
    new_skill.emit_clicked();
    let editor: adw::Dialog = top_dialog(&window);
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(editor.upcast_ref(), &mut buttons);
    let save = buttons
        .into_iter()
        .find(|b| b.label().as_deref() == Some("Save"))
        .expect("Save");
    assert!(!save.is_sensitive());
    entry(&editor, "Name").set_text("Bad Name");
    entry(&editor, "Description").set_text("Summarise a thread");
    assert!(!save.is_sensitive());
    entry(&editor, "Name").set_text("summarise");
    assert!(save.is_sensitive());
    sent.borrow_mut().clear();
    save.emit_clicked();
    until("the skill is sent", || !sent.borrow().is_empty());
    let (host_id, command) = sent.borrow()[0].clone();
    assert_eq!(host_id, HostId::new("devbox"));
    let CommandBody::PutSkill { name, files } = command else {
        panic!("{command:?}");
    };
    assert_eq!(name, "summarise");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "SKILL.md");
    assert_eq!(
        String::from_utf8_lossy(&files[0].data.0),
        "---\nname: summarise\ndescription: Summarise a thread\n---\n\n\n"
    );
    assert_eq!(sent.borrow().len(), 1);

    // A new skill named as one of the library's replaces it, so it asks first and sends
    // nothing until confirmed.
    new_skill.emit_clicked();
    let editor: adw::Dialog = top_dialog(&window);
    entry(&editor, "Name").set_text("deploy");
    entry(&editor, "Description").set_text("Ship it");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(editor.upcast_ref(), &mut buttons);
    let replace = buttons
        .into_iter()
        .find(|b| b.label().as_deref() == Some("Replace…"))
        .expect("Replace…");
    sent.borrow_mut().clear();
    replace.emit_clicked();
    let confirmation: adw::Dialog = top_dialog(&window);
    assert_eq!(confirmation.title(), "Replace this skill?");
    // Its red button names where the skill is replaced.
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(confirmation.upcast_ref(), &mut buttons);
    assert!(
        buttons
            .iter()
            .any(|b| b.label().as_deref() == Some("Replace on all your machines")),
        "no Replace on all your machines"
    );
    assert!(sent.borrow().is_empty());
    confirmation.close();
    editor.close();
    settle(Duration::from_millis(50));

    // Import from git.
    import.emit_clicked();
    let sheet: adw::Dialog = top_dialog(&window);
    let mut toggles: Vec<gtk::ToggleButton> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut toggles);
    toggles
        .iter()
        .find(|t| t.label().as_deref() == Some("Git"))
        .expect("Git")
        .set_active(true);
    entry(&sheet, "https://github.com/you/skills.git").set_text("https://github.com/acme/more.git");
    entry(
        &sheet,
        "skills/review-pr, or empty for the whole repository",
    )
    .set_text("skills/lint");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut buttons);
    sent.borrow_mut().clear();
    buttons
        .into_iter()
        .find(|b| b.label().as_deref() == Some("Import"))
        .expect("Import")
        .emit_clicked();
    until("the import is sent", || !sent.borrow().is_empty());
    assert_eq!(
        sent.borrow()[0].1,
        CommandBody::ImportSkill {
            git_url: "https://github.com/acme/more.git".to_owned(),
            path: Some("skills/lint".to_owned()),
        }
    );

    // Delete, once confirmed.
    let mut buttons: Vec<gtk::Button> = Vec::new();
    for row in skills.rows(crate::skills::Tab::Library) {
        crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
    }
    buttons
        .iter()
        .find(|b| b.tooltip_text().as_deref() == Some("Delete deploy"))
        .expect("Delete deploy")
        .emit_clicked();
    // It names the skill and every machine, and, as it reaches all of them, wants the name typed.
    let confirmation: adw::Dialog = top_dialog(&window);
    assert_eq!(confirmation.title(), "Delete this skill?");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(confirmation.upcast_ref(), &mut buttons);
    let delete = buttons
        .into_iter()
        .find(|b| b.label().as_deref() == Some("Delete from all your machines"))
        .expect("Delete from all your machines");
    assert!(!delete.is_sensitive());
    let mut entries: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(confirmation.upcast_ref(), &mut entries);
    entries
        .first()
        .expect("the name to type")
        .set_text("deploy");
    assert!(delete.is_sensitive());
    sent.borrow_mut().clear();
    delete.emit_clicked();
    until("the delete is sent", || !sent.borrow().is_empty());
    assert_eq!(
        sent.borrow()[0],
        (
            HostId::new("devbox"),
            CommandBody::DeleteSkill {
                name: "deploy".to_owned()
            }
        )
    );
}

#[gtk::test]
fn a_projects_settings_show_where_it_is_and_send_their_changes() {
    let (window, sent) = skills_window();
    window.pick_for_test(crate::lists::Section::Project(
        herder_protocol::ProjectId::new("github.com/acme/web"),
    ));
    let settings = window.open_project_settings_for_test();
    assert_eq!(settings.subtitle(), "On 1 machine · github.com/acme/web");
    let texts = window.window_texts();
    for wanted in [
        "Appearance",
        "None found in the clone",
        "New sessions",
        "What agents may do without asking",
        "Most room left",
        "Machines",
        "/home/dev/src/web",
        "1 session",
        "Not cloned · clones git@github.com:acme/web.git into its projects folder",
        "MCP servers &amp; skills",
        "1 checked-in skill",
        "Danger zone",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let rows = settings.rows();
    let private = rows
        .iter()
        .filter_map(|row| row.clone().downcast::<adw::SwitchRow>().ok())
        .find(|row| row.title() == "Keep artifacts private")
        .expect("the switch");
    private.set_active(true);
    until("the settings are sent", || !sent.borrow().is_empty());
    assert!(matches!(
        &sent.borrow()[0],
        (host, CommandBody::SetProjectSettings { name: Some(name), private_artifacts: true, .. })
            if host == &HostId::new("devbox") && name == "web"
    ));

    // laptop can clone it.
    let mut buttons: Vec<gtk::Button> = Vec::new();
    for row in &rows {
        crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
    }
    sent.borrow_mut().clear();
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Clone"))
        .expect("Clone")
        .emit_clicked();
    until("the clone is sent", || !sent.borrow().is_empty());
    assert_eq!(
        sent.borrow()[0],
        (
            HostId::new("laptop"),
            CommandBody::CloneProject {
                url: "git@github.com:acme/web.git".to_owned(),
                path: None
            }
        )
    );
}

/// A widget's labels and rows' titles, in order.
fn dialog_texts(dialog: &adw::Dialog) -> Vec<String> {
    let mut labels: Vec<gtk::Label> = Vec::new();
    crate::window::find_all_for_test(dialog.upcast_ref(), &mut labels);
    labels
        .iter()
        .filter(|label| label.is_visible())
        .map(|label| label.label().to_string())
        .collect()
}

/// `studio` with trash-can's people as [`trash_can`] has them, what it remembers, and a
/// conversation it started for Kim in #general.
fn bot_people_window() -> (MainWindow, Rc<RefCell<Vec<CommandBody>>>) {
    use crate::lists::tests::bot_head;
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |_: HostId, command: CommandBody| {
        log.borrow_mut().push(command.clone());
        Box::pin(async move {
            let fact = serde_json::json!({
                "id": "f1", "text": "Ada leads payments", "learned_at": "2026-12-01T00:00:00Z",
                "by": "Ada", "place": { "type": "channel", "name": "infra" },
            });
            let memory = |facts: Vec<serde_json::Value>| CommandResult::BotMemory {
                bot_id: herder_protocol::BotId::new("trash-can"),
                memory: serde_json::from_value(serde_json::json!({ "facts": facts }))
                    .expect("a memory"),
            };
            Ok(match command {
                CommandBody::ListBots => CommandResult::Bots {
                    bots: vec![trash_can()],
                },
                CommandBody::GetBotMemory { .. } => memory(vec![fact]),
                CommandBody::SetBotFact { text, .. } => memory(vec![
                    fact,
                    serde_json::json!({
                        "id": "f2", "text": text, "learned_at": "2026-12-02T00:00:00Z",
                    }),
                ]),
                CommandBody::ListPeople => CommandResult::People {
                    people: vec![
                        serde_json::from_value(serde_json::json!({
                            "person_id": "p-alex", "name": "Alex Doe", "role": "member",
                            "passkeys": [], "devices": [],
                        }))
                        .expect("a person"),
                    ],
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    let mut fleet = bot_fleet();
    fleet[0].sessions = vec![bot_head(
        "b1",
        "trash-can",
        "Kim",
        herder_protocol::BotPlace::Channel {
            name: "general".to_owned(),
        },
    )];
    window.show_machines(&fleet);
    window.root().present();
    (window, sent)
}

#[gtk::test]
fn a_bot_on_a_machine_linked_to_a_hub_sends_each_sender_to_their_personal_agent() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_sender(Rc::new(move |_: HostId, command: CommandBody| {
        Box::pin(async move {
            Ok(match command {
                CommandBody::ListBots => CommandResult::Bots {
                    bots: vec![trash_can()],
                },
                CommandBody::GetHubLink => CommandResult::HubLink {
                    is_hub: false,
                    hub: Some(herder_protocol::LinkedHub {
                        address: "home.example.net:7447".to_owned(),
                        fingerprint: "ab12".to_owned(),
                        backup: true,
                        secrets: false,
                        cliproxyapi: None,
                    }),
                    volume: None,
                    local_hub: false,
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    window.show_machines(&bot_fleet());
    window.root().present();
    window.pick_for_test(crate::lists::Section::Integrations);
    until("the bots", || {
        has(&window.integrations_texts(), "1 workspace")
    });
    window.open_bot(
        &HostId::new("studio"),
        &herder_protocol::BotId::new("trash-can"),
    );
    until("the hub", || {
        has(&window.integrations_texts(), "personal agent")
    });
    let texts = window.integrations_texts();
    for wanted in [
        "Messages",
        "Each person talks to their own personal agent",
        "Linked to home.example.net:7447.",
        "Reply there to answer its questions; Stop stops it.",
        "People",
        "Remove bot",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // A bot with a hub starts no sessions of its own, so nothing says what they run on.
    assert!(!has(&texts, "New threads"), "{texts:?}");
}

#[gtk::test]
fn a_bots_person_sheet_changes_their_switches_and_herder_user() {
    let (window, sent) = bot_people_window();
    window.pick_for_test(crate::lists::Section::Integrations);
    until("the bots", || {
        has(&window.integrations_texts(), "1 workspace")
    });
    window.open_bot(
        &HostId::new("studio"),
        &herder_protocol::BotId::new("trash-can"),
    );
    until("the memory", || has(&window.integrations_texts(), "1 fact"));
    window
        .integrations_rows()
        .iter()
        .find(|row| row.title() == "Alex")
        .expect("Alex's row")
        .emit_activate();
    let sheet = top_dialog(&window);
    until("the machine's people", || {
        sent.borrow().contains(&CommandBody::ListPeople)
    });
    settle(Duration::from_millis(50));
    let texts = dialog_texts(&sheet);
    for wanted in [
        "Alex",
        "U04ALEX002",
        "Message the bot directly",
        "Alex’s DMs to trash-can start sessions",
        "May bind channels to projects and change trash-can’s memory from chat",
        "herder user",
        "Role: Driver",
        "Remove…",
        "Done",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let mut switches: Vec<adw::SwitchRow> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut switches);
    let on: Vec<bool> = switches.iter().map(|s| s.is_active()).collect();
    assert_eq!(on, [true, true, false, false, false]);
    sent.borrow_mut().clear();
    switches[3].set_active(true);
    let mut picks: Vec<adw::ComboRow> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut picks);
    picks[0].set_selected(1);
    settle(Duration::from_millis(50));
    let puts: Vec<herder_protocol::Bot> = sent
        .borrow()
        .iter()
        .filter_map(|command| match command {
            CommandBody::PutBot { bot } => Some((**bot).clone()),
            _ => None,
        })
        .collect();
    assert!(puts[0].allow[1].notify);
    let last = puts.last().expect("a put");
    assert!(last.allow[1].notify);
    assert_eq!(
        last.allow[1].user_id.as_ref().map(|id| id.as_str()),
        Some("p-alex")
    );
    assert!(has(&dialog_texts(&sheet), "Role: Custom"));

    // Removing them asks first, naming the bot they are removed from, and only then removes.
    sent.borrow_mut().clear();
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Remove…"))
        .expect("Remove…")
        .emit_clicked();
    settle(Duration::from_millis(50));
    let ask = top_dialog(&window);
    assert_eq!(ask.title(), "Remove this person?");
    let texts = dialog_texts(&ask);
    for wanted in [
        "Alex",
        "U04ALEX002",
        "Can be undone",
        "Remove from bot trash-can",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    assert!(sent.borrow().is_empty());
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(ask.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Remove from bot trash-can"))
        .expect("the confirm button")
        .emit_clicked();
    settle(Duration::from_millis(50));
    assert!(sent.borrow().iter().any(|command| matches!(
        command,
        CommandBody::PutBot { bot } if !bot.allow.iter().any(|u| u.external_user_id == "U04ALEX002")
    )));
}

#[gtk::test]
fn a_bots_instructions_and_memory_open_in_one_sheet() {
    let (window, sent) = bot_people_window();
    window.pick_for_test(crate::lists::Section::Integrations);
    until("the bots", || {
        has(&window.integrations_texts(), "1 workspace")
    });
    window.open_bot(
        &HostId::new("studio"),
        &herder_protocol::BotId::new("trash-can"),
    );
    until("the memory", || has(&window.integrations_texts(), "1 fact"));
    assert!(has(&window.integrations_texts(), "None"));
    window
        .integrations_rows()
        .iter()
        .find(|row| row.title() == "Memory")
        .expect("the knowledge row")
        .emit_activate();
    let sheet = top_dialog(&window);
    until("the facts", || {
        has(&dialog_texts(&sheet), "Ada leads payments")
    });
    let texts = dialog_texts(&sheet);
    for wanted in [
        "Instructions & memory",
        "Instructions",
        "Markdown. Every new session the bot starts is told these first.",
        "Memory · 1",
        "Learned from Ada in #infra",
        "People can also tell the bot to remember or forget things in chat.",
        "Clear memory…",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let mut entries: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut entries);
    let add = entries
        .iter()
        .find(|row| row.title() == "Add a fact, such as who leads a team")
        .expect("the add row");
    add.set_text("Releases go out on Tuesdays");
    add.emit_by_name::<()>("apply", &[]);
    until("the new fact", || has(&dialog_texts(&sheet), "Memory · 2"));
    assert!(sent.borrow().iter().any(|command| matches!(
        command,
        CommandBody::SetBotFact { fact_id: None, text, .. } if text == "Releases go out on Tuesdays"
    )));

    // Clearing the memory asks first and says nothing brings the facts back.
    sent.borrow_mut().clear();
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(sheet.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Clear memory…"))
        .expect("Clear memory…")
        .emit_clicked();
    settle(Duration::from_millis(50));
    let ask = top_dialog(&window);
    assert_eq!(ask.title(), "Delete this memory?");
    let texts = dialog_texts(&ask);
    for wanted in [
        "This can’t be undone",
        "herder keeps no copy. The bot knows these facts again only if someone tells it.",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    assert!(sent.borrow().is_empty());
}

#[gtk::test]
fn bots_list_the_bots_conversations_by_bot() {
    let (window, _) = bot_people_window();
    window.pick_for_test(crate::lists::Section::Bots(None));
    settle(Duration::from_millis(200));
    assert_eq!(window.list_title().0, "Bots");
    let texts = window.list_texts();
    for wanted in ["trash-can", "Title of b1", "Kim · #general"] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let sidebar = window.sidebar_texts();
    // laptop's ops, offline, then studio's trash-can.
    let at = sidebar.iter().position(|t| t == "Bots").expect("Bots");
    assert_eq!(sidebar[at + 1..at + 3], ["ops", "trash-can"]);
    // Each bot's row filters Bots to its own.
    window.pick_for_test(crate::lists::Section::Bots(Some((
        HostId::new("studio"),
        herder_protocol::BotId::new("trash-can"),
    ))));
    settle(Duration::from_millis(200));
    assert_eq!(window.list_title().0, "trash-can");
    // Kept out of its project.
    window.pick_for_test(crate::lists::Section::Project(
        herder_protocol::ProjectId::new("p-api"),
    ));
    settle(Duration::from_millis(200));
    assert!(!has(&window.list_texts(), "Title of b1"));
}

/// A hub reached through its tunnel, a machine pinned to the hub's relay, one on Tailscale,
/// one at home: as the Mac's Remote access screenshots show it.
pub fn remote_fleet() -> Vec<herder_client_core::Machine> {
    use crate::lists::tests::machine;
    let host = |id: &str, relay: bool| -> herder_protocol::FleetHost {
        serde_json::from_value(serde_json::json!({ "host_id": id, "host_name": id, "online": true, "last_seen": "2026-11-01T00:00:00Z", "relay": relay }))
            .expect("a host")
    };
    let connected = |machine: &mut herder_client_core::Machine, address: &str, rtt: u32| {
        machine.address = Some(address.to_owned());
        machine.quality.last_rtt_ms = Some(rtt);
        machine.quality.average_rtt_ms = Some(rtt);
    };
    let mut hub = machine("herder-hub-0", "herder-hub-0", Vec::new());
    hub.hosts = vec![
        host("work-mbp", true),
        host("trash-can-01", true),
        host("draugelis", false),
    ];
    hub.addresses = vec![
        "192.168.1.4:7448".to_owned(),
        "wss://hub.example.com".to_owned(),
    ];
    connected(&mut hub, "wss://hub.example.com", 20);
    hub.address_headers.insert(
        "wss://hub.example.com".to_owned(),
        vec![
            "cf-access-client-id".to_owned(),
            "cf-access-client-secret".to_owned(),
        ],
    );
    let mut work = machine("work-mbp", "work-mbp", Vec::new());
    work.addresses = vec![
        "work.tail1.ts.net:7447".to_owned(),
        "hub://herder-hub-0".to_owned(),
    ];
    connected(&mut work, "hub://herder-hub-0", 12);
    work.pinned_address = Some("hub://herder-hub-0".to_owned());
    let mut can = machine("trash-can-01", "trash-can-01", Vec::new());
    can.addresses = vec!["can.tail1.ts.net:7447".to_owned()];
    connected(&mut can, "can.tail1.ts.net:7447", 38);
    let mut draugelis = machine("draugelis", "draugelis", Vec::new());
    draugelis.addresses = vec!["172.20.40.12:7447".to_owned()];
    connected(&mut draugelis, "172.20.40.12:7447", 61);
    vec![work, can, draugelis, hub]
}

/// What the hub of [`remote_fleet`] says of its remote access: its WireGuard on, to an owner.
pub fn remote_answers(command: &CommandBody) -> Result<CommandResult, String> {
    Ok(match command {
        CommandBody::GetRemoteAccess | CommandBody::SetRemoteAccess { .. } => {
            CommandResult::RemoteAccess {
                remote_access: Box::new(
                    serde_json::from_value(serde_json::json!({
                        "settings": { "wireguard": { "port": 51900, "endpoint": "home.example.net:51900" } },
                        "wireguard": { "endpoint": "home.example.net:51900", "enrolled": true },
                    }))
                    .expect("remote access"),
                ),
            }
        }
        CommandBody::ListSecrets => CommandResult::Secrets {
            sets: Vec::new(),
            secrets: Vec::new(),
        },
        _ => CommandResult::Applied,
    })
}

/// The client as Remote access drives it, each call logged.
pub struct RemoteOps(pub Rc<RefCell<Vec<String>>>);

impl crate::machines::MachineOps for RemoteOps {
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
    fn share(&self, done: Box<dyn FnOnce(Result<herder_client_core::FleetLink, String>)>) {
        done(Ok(shared_link()));
    }
    fn install_provider(
        &self,
        host_id: HostId,
        provider: herder_protocol::Provider,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        self.0
            .borrow_mut()
            .push(format!("install {} {}", provider.as_str(), host_id));
        done(Ok(()));
    }
    fn set_addresses(&self, host_id: HostId, addresses: Vec<String>) -> Result<(), String> {
        self.0
            .borrow_mut()
            .push(format!("addresses {host_id} {}", addresses.join(" ")));
        Ok(())
    }
    fn connect_through(&self, _: HostId, _: String, _: Box<dyn FnOnce(Result<(), String>)>) {}
    fn set_route(
        &self,
        host_id: HostId,
        address: String,
        choice: herder_client_core::RouteChoice,
    ) -> Result<(), String> {
        self.0
            .borrow_mut()
            .push(format!("route {host_id} {address} {choice:?}"));
        Ok(())
    }
    fn wireguard_tunnels(&self) -> Vec<herder_client_core::WireGuardTunnel> {
        vec![herder_client_core::WireGuardTunnel {
            id: "home-router".to_owned(),
            name: "Home router".to_owned(),
            endpoint: "home.example.net:51821".to_owned(),
            addresses: vec!["10.8.0.2/32".to_owned()],
            allowed_ips: vec!["172.20.40.0/24".to_owned()],
            kind: herder_client_core::WireGuardKind::Imported,
            up: true,
        }]
    }
    fn import_wireguard(&self, name: String, config: String) -> Result<(), String> {
        if !config.contains("[Peer]") {
            return Err("the config has no [Peer]".to_owned());
        }
        self.0.borrow_mut().push(format!("import {name}"));
        Ok(())
    }
    fn remove_wireguard(&self, id: String) -> Result<(), String> {
        self.0.borrow_mut().push(format!("remove {id}"));
        Ok(())
    }
    fn set_address_headers(
        &self,
        host_id: HostId,
        address: String,
        headers: std::collections::HashMap<String, String>,
    ) -> Result<(), String> {
        let mut names: Vec<String> = headers
            .into_iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect();
        names.sort();
        self.0
            .borrow_mut()
            .push(format!("headers {host_id} {address} {}", names.join(" ")));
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

/// Every widget of type `W` in the window, dialogs too.
fn all_in<W: IsA<gtk::Widget>>(window: &MainWindow) -> Vec<W> {
    let mut found = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut found);
    found
}

/// The remote fleet's reach, the Hub row's title and the page's status.
const REACHED: &str =
    "Works from anywhere through the hub’s public address, your router’s VPN and Tailscale";

#[gtk::test]
fn remote_access_reads_the_fleets_reach_and_changes_its_routes() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |_: HostId, command: CommandBody| {
        log.borrow_mut().push(command.clone());
        Box::pin(async move { remote_answers(&command) })
    }));
    let calls = Rc::new(RefCell::new(Vec::new()));
    window.set_ops(Rc::new(RemoteOps(Rc::clone(&calls))));
    window.show_machines(&remote_fleet());
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    until("the remote access row", || {
        has(&window.hub_texts(), REACHED)
    });
    window
        .hub_rows()
        .into_iter()
        .find(|row| row.title() == REACHED)
        .expect("the row")
        .emit_activate();
    settle(Duration::from_millis(50));

    // The reach in a sentence, each machine's route, then every way in with its state.
    let summary = REACHED;
    let texts = window.hub_texts();
    for wanted in [
        summary,
        "Machines",
        "Through herder-hub-0 · 12 ms",
        "Tailscale · 38 ms",
        "Local network · 61 ms",
        "Ways in",
        "Public address",
        "hub.example.com",
        "Tailscale",
        "2 machines · 1 answering",
        "VPN app",
        "Your WireGuard",
        "1 config · up now",
        "herder’s VPN",
        "Cloudflare",
        "Browser sign-in",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // Nothing reaches the fleet only when nothing is set up, so no import leads the page.
    assert!(!has(&texts, "Import WireGuard config…"));
    // The working ways come first, and each opens on its facts, one at a time.
    let ways: Vec<adw::ExpanderRow> = all_in(&window);
    let ways: Vec<adw::ExpanderRow> = ways
        .into_iter()
        .filter(|row| row.has_css_class("way-in"))
        .collect();
    let names: Vec<String> = ways.iter().map(|row| row.title().to_string()).collect();
    assert_eq!(names.first().map(String::as_str), Some("Public address"));
    assert_eq!(names.last().map(String::as_str), Some("Browser sign-in"));
    let public = &ways[0];
    let tailscale = ways
        .iter()
        .find(|row| row.title() == "Tailscale")
        .expect("Tailscale");
    public.set_expanded(true);
    tailscale.set_expanded(true);
    assert!(!public.is_expanded());
    let texts = window.hub_texts();
    for wanted in [
        "Connected through it now",
        "Sends cf-access-client-id, cf-access-client-secret",
        "Open herder-hub-0",
        "Home router",
        "Import another…",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }

    // A route is pinned, disabled or moved through its menu.
    let menus: Vec<gtk::MenuButton> = all_in(&window);
    let menu = menus
        .iter()
        .find(|m| m.tooltip_text().as_deref() == Some("How this route is used"))
        .expect("a route's menu");
    assert_eq!(menu.label().as_deref(), Some("Automatic"));
    menu.activate_action("route.choice", Some(&"disabled".to_variant()))
        .expect("the choice");
    menu.activate_action("route.later", None).expect("later");
    assert_eq!(
        *calls.borrow(),
        [
            "route work-mbp work.tail1.ts.net:7447 Disabled",
            "addresses work-mbp hub://herder-hub-0 work.tail1.ts.net:7447",
        ]
    );
    calls.borrow_mut().clear();

    // A config is imported from its text, after a refusal shows in the dialog.
    let import: Vec<gtk::Button> = all_in(&window);
    import
        .iter()
        .find(|b| b.label().as_deref() == Some("Import another…"))
        .expect("Import another…")
        .emit_clicked();
    settle(Duration::from_millis(50));
    let views: Vec<gtk::TextView> = all_in(&window);
    let text = views.last().expect("the config's text");
    text.buffer().set_text("[Interface]");
    entry(&window.root(), "Name").set_text("Office");
    let buttons: Vec<gtk::Button> = all_in(&window);
    let save = buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Import"))
        .expect("Import")
        .clone();
    save.emit_clicked();
    assert!(has(&window.window_texts(), "the config has no [Peer]"));
    text.buffer().set_text("[Interface]\n[Peer]");
    save.emit_clicked();
    settle(Duration::from_millis(50));
    assert_eq!(*calls.borrow(), ["import Office"]);
    calls.borrow_mut().clear();

    // Turning the hub's WireGuard off asks first, naming the hub and what every machine
    // loses, and needs the endpoint typed; then it keeps the rest of the hub's settings.
    let buttons: Vec<gtk::Button> = all_in(&window);
    buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Turn off on hub…"))
        .expect("Turn off on hub…")
        .emit_clicked();
    settle(Duration::from_millis(50));
    let texts = window.window_texts();
    for wanted in [
        "Turn off this Hub WireGuard?",
        "Every machine on hub herder-hub-0",
        "This can’t be undone",
        "The hub’s WireGuard keys and every device’s pairing are deleted. Turned on again, it has \
         new keys, and each device joins it again on its next connection.",
        "Type home.example.net:51900 to confirm",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let buttons: Vec<gtk::Button> = all_in(&window);
    let confirm = buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Turn off on hub herder-hub-0"))
        .expect("the confirmation")
        .clone();
    assert!(!confirm.is_sensitive());
    let entries: Vec<adw::EntryRow> = all_in(&window);
    entries
        .iter()
        .find(|e| e.title() == "Type home.example.net:51900 to confirm")
        .expect("the confirmation's field")
        .set_text("home.example.net:51900");
    assert!(confirm.is_sensitive());
    assert!(!sent.borrow().iter().any(|command| matches!(
        command,
        CommandBody::SetRemoteAccess { settings } if settings.wireguard.is_none()
    )));
    confirm.emit_clicked();
    settle(Duration::from_millis(50));
    assert!(sent.borrow().iter().any(|command| matches!(
        command,
        CommandBody::SetRemoteAccess { settings } if settings.wireguard.is_none()
    )));
}

#[gtk::test]
fn proxy_headers_are_typed_as_name_value_lines() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.root().present();
    let calls = Rc::new(RefCell::new(Vec::new()));
    crate::remote_page::address_headers(
        &window.root(),
        Rc::new(RemoteOps(Rc::clone(&calls))),
        &HostId::new("herder-hub-0"),
        "wss://hub.example.com",
        &[
            "cf-access-client-secret".to_owned(),
            "cf-access-client-id".to_owned(),
        ],
    );
    settle(Duration::from_millis(50));
    let texts = window.window_texts();
    for wanted in [
        "Proxy headers",
        "wss://hub.example.com",
        "Headers",
        "One per line, as Name: value. Sends cf-access-client-id, cf-access-client-secret now; \
         saving replaces them. Kept on this device only, never sent to the machine.",
        "Remove headers…",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let views: Vec<gtk::TextView> = all_in(&window);
    let text = views.last().expect("the headers");
    let buttons: Vec<gtk::Button> = all_in(&window);
    let save = buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Save"))
        .expect("Save")
        .clone();
    text.buffer().set_text("CF-Access-Client-Id abc");
    save.emit_clicked();
    assert!(has(
        &window.window_texts(),
        "“CF-Access-Client-Id abc” is not Name: value"
    ));
    assert!(calls.borrow().is_empty());
    text.buffer()
        .set_text("CF-Access-Client-Id: abc\nCF-Access-Client-Secret: s3cret\n");
    save.emit_clicked();
    assert_eq!(
        *calls.borrow(),
        [
            "headers herder-hub-0 wss://hub.example.com CF-Access-Client-Id=abc CF-Access-Client-Secret=s3cret"
        ]
    );
}

/// The commands a window sent, with the machine each went to.
type SentTo = Rc<RefCell<Vec<(HostId, CommandBody)>>>;

/// The api session asking for a secret: `request` an agent's `request_secret`, else its
/// `store_secret`; a window whose machines include `hub-0`, the hub box fetches secrets
/// from, and the commands it sends with the machine each went to.
pub fn secret_asked(request: bool) -> (MainWindow, SentTo) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id, command| {
        log.borrow_mut().push((host_id, command.clone()));
        let reply = match command {
            CommandBody::GetHubLink => serde_json::from_value(serde_json::json!({
                "type": "hub_link",
                "is_hub": false,
                "hub": {
                    "address": "hub-0:7447",
                    "fingerprint": "CD".repeat(32),
                    "backup": true,
                    "secrets": true,
                },
            }))
            .expect("a hub link"),
            CommandBody::ListSecrets => serde_json::from_value(serde_json::json!({
                "type": "secrets",
                "sets": [
                    { "name": "homelab", "hosts": ["h1"] },
                    { "name": "personal", "hosts": [] },
                ],
                "secrets": [{
                    "set": "personal",
                    "name": "CF_HOMELAB_ACCESS_TOKEN",
                    "description": "Old token",
                    "updated_at": "2026-01-01T00:00:00Z",
                }],
            }))
            .expect("the secrets"),
            CommandBody::GetSecretToStore { .. } => CommandResult::SecretToStore {
                value: herder_protocol::SecretValue::new("-----BEGIN KEY-----").expect("a value"),
            },
            _ => CommandResult::Applied,
        };
        Box::pin(async move { Ok(reply) })
    }));
    let (status, mut update) = moment("approval");
    for event in &mut update.events {
        if let EventBody::ItemAdded { item } = &mut event.body
            && let herder_protocol::ItemBody::ToolCall { name, input } = &mut item.body
            && item.id == herder_protocol::ItemId::new("c6")
        {
            let tool = if request {
                "request_secret"
            } else {
                "store_secret"
            };
            *name = format!("mcp__herder__{tool}");
            *input = serde_json::json!({});
        }
        if let EventBody::ApprovalRequested {
            secret,
            secret_request,
            ..
        } = &mut event.body
        {
            if request {
                *secret_request = Some(herder_protocol::SecretRequest {
                    set: "homelab".to_owned(),
                    name: "CF_HOMELAB_ACCESS_TOKEN".to_owned(),
                    description: "Cloudflare API token, Zone DNS edit on homelab.dev. \
                                  dash.cloudflare.com/profile/api-tokens → Create Token → \
                                  Edit zone DNS → homelab.dev"
                        .to_owned(),
                    replaces: false,
                });
            } else {
                *secret = Some(herder_protocol::SecretStoreRequest {
                    path: "~/Downloads/AuthKey_X.p8".to_owned(),
                    bytes: 257,
                    fingerprint: "1a2b3c4d".to_owned(),
                    set: "homelab".to_owned(),
                    name: "ASC_PRIVATE_KEY".to_owned(),
                    description: "App Store Connect API key".to_owned(),
                    delete_file_after: true,
                });
            }
        }
    }
    let mut fleet = machines(status);
    let mut hub = crate::lists::tests::machine("hub", "hub-0", Vec::new());
    hub.fingerprint = "cd".repeat(32);
    fleet.push(hub);
    window.show_machines(&fleet);
    window.apply(&api(), &update);
    window.open(&api());
    (window, sent)
}

/// Whether the secret card says storing replaces a value.
fn warns_of_replacing(view: &crate::session_view::SessionView) -> bool {
    let mut boxes: Vec<gtk::Box> = Vec::new();
    crate::window::find_all_for_test(&view.request_card().expect("the card"), &mut boxes);
    boxes
        .iter()
        .any(|b| b.has_css_class("replaces") && b.get_visible())
}

fn to_hub(sent: &[(HostId, CommandBody)]) -> Vec<CommandBody> {
    sent.iter()
        .filter(|(host, _)| *host == HostId::new("hub"))
        .map(|(_, command)| command.clone())
        .collect()
}

#[gtk::test]
fn a_secret_request_stores_the_value_on_the_hub_in_the_set_picked() {
    let (window, sent) = secret_asked(true);
    let view = window.session_view();
    assert_eq!(view.bottom_child().as_deref(), Some("request"));
    until("the hub's sets", || {
        has(&view.request_texts(), "→ homelab · hub-0")
    });
    let texts = view.request_texts();
    for wanted in [
        "CF_HOMELAB_ACCESS_TOKEN",
        "Decline",
        "Cloudflare API token, Zone DNS edit on homelab.dev.",
        "Create Token",
        "Edit zone DNS",
        "Paste",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // The Board's card opens the session for the value rather than allowing it blind.
    let buttons = |label: &str| {
        let mut all: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(window.root().upcast_ref(), &mut all);
        all.iter()
            .filter(|b| b.label().as_deref() == Some(label))
            .count()
    };
    until("the Board's card", || buttons("Open") == 1);
    assert_eq!(buttons("Allow"), 0);
    // homelab holds no such secret; personal does, and says storing there replaces it.
    assert!(!warns_of_replacing(view));
    view.pick_secret_set("personal");
    assert!(has(&view.request_texts(), "→ personal · hub-0"));
    assert!(warns_of_replacing(view));

    view.enter_secret("cf-token-value");
    until("the value is stored", || {
        sent.borrow()
            .iter()
            .any(|(_, c)| matches!(c, CommandBody::ConfirmSecretStored { .. }))
    });
    let hub = to_hub(&sent.borrow());
    assert!(
        hub.iter().any(|c| matches!(c,
            CommandBody::PutSecret { set, name, description, value, .. }
                if set == "personal" && name == "CF_HOMELAB_ACCESS_TOKEN"
                    && description.starts_with("Cloudflare API token")
                    && value.expose() == "cf-token-value")),
        "{hub:?}"
    );
    let confirmed = sent
        .borrow()
        .iter()
        .find(|(_, c)| matches!(c, CommandBody::ConfirmSecretStored { .. }))
        .cloned();
    assert_eq!(
        confirmed,
        Some((
            HostId::new("h1"),
            CommandBody::ConfirmSecretStored {
                session_id: SessionId::new("s-api"),
                approval_id: ApprovalId::new("ap1"),
                set: "personal".to_owned(),
                assertion: None,
            }
        ))
    );

    view.click("Decline");
    settle(Duration::from_millis(50));
    assert_eq!(
        sent.borrow().last().map(|(_, c)| c.clone()),
        Some(CommandBody::AnswerApproval {
            session_id: SessionId::new("s-api"),
            approval_id: ApprovalId::new("ap1"),
            decision: ApprovalDecision::Deny,
        })
    );
}

#[gtk::test]
fn an_empty_secret_is_not_stored() {
    let (window, sent) = secret_asked(true);
    let view = window.session_view();
    until("the hub's sets", || {
        has(&view.request_texts(), "→ homelab · hub-0")
    });
    view.enter_secret("");
    settle(Duration::from_millis(50));
    assert!(
        to_hub(&sent.borrow())
            .iter()
            .all(|c| matches!(c, CommandBody::ListSecrets))
    );
}

#[gtk::test]
fn allowing_a_store_secret_puts_the_machines_value_on_the_hub() {
    let (window, sent) = secret_asked(false);
    let view = window.session_view();
    until("the hub's name", || {
        has(&view.request_texts(), "Store ASC_PRIVATE_KEY on hub-0?")
    });
    let texts = view.request_texts();
    for wanted in [
        "△ approval",
        "store_secret",
        "App Store Connect API key",
        "From",
        "~/Downloads/AuthKey_X.p8 · 257 B",
        "Set",
        "Deleted once stored",
        "Fingerprint",
        "1a2b3c4d",
        "Allow",
        "Deny",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    view.pick_secret_set("personal");
    view.click("Allow");
    until("the value is stored", || {
        sent.borrow()
            .iter()
            .any(|(_, c)| matches!(c, CommandBody::ConfirmSecretStored { .. }))
    });
    let sent = sent.borrow();
    assert!(
        sent.iter().any(|(host, c)| *host == HostId::new("h1")
            && matches!(c, CommandBody::GetSecretToStore { .. }))
    );
    assert!(to_hub(&sent).iter().any(|c| matches!(c,
        CommandBody::PutSecret { set, name, value, .. }
            if set == "personal" && name == "ASC_PRIVATE_KEY"
                && value.expose() == "-----BEGIN KEY-----")));
    // Allow never answers the approval itself: the machine resolves it once confirmed.
    assert!(
        !sent
            .iter()
            .any(|(_, c)| matches!(c, CommandBody::AnswerApproval { .. }))
    );
}

/// A prompt queued on the machine: `by` a user, or another agent's message.
fn queued(id: &str, text: &str, by: &str, agent: bool) -> herder_protocol::QueuedPrompt {
    serde_json::from_value(serde_json::json!({
        "prompt_id": id,
        "text": text,
        "images": if id == "q1" { 2 } else { 0 },
        "files": 0,
        "by": by,
        "agent_message": agent.then(|| serde_json::json!({
            "sender_session_id": "s-docs", "message_id": "m1", "hop_count": 1,
            "permission_ceiling": "ask",
        })),
    }))
    .expect("a queued prompt")
}

#[gtk::test]
fn the_queue_shows_over_the_composer_and_sends_merges_and_moves_its_messages() {
    let (window, sent) = open("chat");
    let (status, _) = moment("chat");
    let mut fleet = machines(status);
    fleet[0].sessions[0].queue = vec![
        queued("q1", "Then add a metrics endpoint", "dev", false),
        queued("q2", "The docs say the port is 8080", "agent", true),
        queued("q3", "And update the changelog", "dev", false),
    ];
    window.show_machines(&fleet);
    let tray = window.session_view().queue_tray();
    let shown = tray.shown().expect("the tray");
    for wanted in [
        "Runs after this turn",
        "3",
        "Merge into one",
        "Then add a metrics endpoint",
        "2",
        // The agent that sent it, by its session's title.
        "Title of s-docs",
        "The docs say the port is 8080",
    ] {
        assert!(has(&shown, wanted), "{wanted} in {shown:?}");
    }
    tray.act("send-now", 1);
    tray.act("up", 2);
    tray.click_merge();
    until("the commands", || sent.borrow().len() >= 3);
    let sent = sent.borrow();
    let ids = |list: &[herder_protocol::PromptId]| {
        list.iter()
            .map(|id| id.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(sent.iter().any(|c| matches!(
        c,
        CommandBody::SendQueuedNow { prompt_id, .. } if prompt_id.as_str() == "q2"
    )));
    assert!(sent.iter().any(|c| matches!(
        c,
        CommandBody::MoveQueued { prompt_id, before: Some(before), .. }
            if prompt_id.as_str() == "q3" && before.as_str() == "q2"
    )));
    assert!(sent.iter().any(|c| matches!(
        c,
        CommandBody::MergeQueued { prompt_ids, .. } if ids(prompt_ids) == ["q1", "q3"]
    )));
}

#[gtk::test]
fn find_steps_through_the_blocks_that_match_from_the_newest() {
    let (window, _) = open("chat");
    let view = window.session_view();
    view.activate("find");
    let find = view.find_bar();
    find.type_query("router");
    let first = find.current().expect("a match");
    assert!(find.position().ends_with("of 2"), "{}", find.position());
    assert!(find.position().starts_with("2 "), "{}", find.position());
    find.step(-1);
    assert!(find.current() < Some(first));
    assert!(find.position().starts_with("1 "), "{}", find.position());
    find.type_query("no such words");
    assert_eq!(find.position(), "No matches");
    assert_eq!(find.current(), None);
}

#[gtk::test]
fn the_rail_marks_each_message_and_shows_it_with_the_start_of_its_reply() {
    let (window, _) = open("switched");
    let rail = window.session_view().checkpoint_rail();
    let prompts = rail.prompts();
    assert_eq!(
        prompts.first().map(String::as_str),
        Some("Add a health endpoint and test it.")
    );
    let card = rail.hover_at(0);
    assert_eq!(card[0], "Add a health endpoint and test it.");
    assert_eq!(card.len(), 2, "{card:?}");
}

#[gtk::test]
fn spawned_children_are_one_card_with_their_states() {
    let (window, _) = open("chat");
    let texts = window.session_view().transcript_texts();
    for wanted in [
        "Started 1 agent",
        "1 running",
        "Title of s-tests",
        "Running",
        "write the tests",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
}

/// The api session after five reports from four of its agents, with the iOS build's in `ios`.
fn reports(ios: SessionStatus) -> MainWindow {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_sender(Rc::new(|_, _| {
        Box::pin(async { Ok(CommandResult::Applied) })
    }));
    window.show_machines(&reports_fleet(ios));
    window.apply(&api(), &moment("reports").1);
    window.open(&api());
    window
}

#[gtk::test]
fn plain_reports_are_one_line_that_opens_the_agents_in_the_inspector() {
    let window = reports(SessionStatus::NeedsYou);
    let view = window.session_view();
    let texts = view.transcript_texts();
    // The five reports, the changelog's two among them, are one line; none of their text.
    assert!(has(&texts, "4 agents reported"), "{texts:?}");
    for report in ["Drafted the 0.29 entries", "Bumped 14 crates", "report:"] {
        assert!(!has(&texts, report), "{report} in {texts:?}");
    }
    // The agents that need the owner still show where they stand.
    assert!(has(&texts, "Needs you"), "{texts:?}");

    view.transcript_button("Read the reports").emit_clicked();
    until("the inspector on the agents", || {
        view.open_inspector().page().as_deref() == Some("agents")
    });
    let agents = view.open_inspector().agent_texts();
    for wanted in [
        "Update the changelog",
        "Check the iOS build on a simulator",
        // The last to report is open, on its latest report.
        "The release notes are in docs/releases/0.29.md, ready for review.",
    ] {
        assert!(has(&agents, wanted), "{wanted} in {agents:?}");
    }
    assert!(!has(&agents, "Grouped the fixes by app"), "{agents:?}");
    // The changelog's first report is a row under its latest.
    view.show_agents(&SessionId::new("s-changelog"));
    let agents = view.open_inspector().agent_texts();
    for wanted in [
        "Grouped the fixes by app",
        "Earlier report",
        "Drafted the 0.29 entries from the PRs merged since 0.28.0.",
    ] {
        assert!(has(&agents, wanted), "{wanted} in {agents:?}");
    }
}

#[gtk::test]
fn a_failed_childs_report_stays_in_the_transcript() {
    let window = reports(SessionStatus::Idle);
    let mut machines = reports_fleet(SessionStatus::Idle);
    // The release notes' child failed after its report: the report stands; the rest are a line.
    if let Some(head) = machines[0]
        .sessions
        .iter_mut()
        .find(|head| head.session_id.as_str() == "s-notes")
    {
        head.status = SessionStatus::Error;
    }
    window.show_machines(&machines);
    settle(Duration::from_millis(100));
    let texts = window.session_view().transcript_texts();
    assert!(
        has(
            &texts,
            "report: The release notes are in docs/releases/0.29.md"
        ),
        "{texts:?}"
    );
    assert!(has(&texts, "3 agents reported"), "{texts:?}");
}

#[gtk::test]
fn a_usage_limit_is_a_card_offering_a_retry_and_another_account_until_closed() {
    let (window, sent) = open("failed");
    let view = window.session_view();
    let texts = view.transcript_texts();
    for wanted in [
        "Claude usage limit reached on the Claude (work) account",
        "It resets 5:20pm (Europe/Vilnius). Or continue on Claude (personal) now.",
        "Retry",
        "Switch account",
        "Details",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    view.click_in_transcript("Retry");
    until("the retry", || {
        sent.borrow().iter().any(|c| matches!(
            c,
            CommandBody::SendPrompt { text, .. } if text == "Good. Now document the endpoint in the README."
        ))
    });
    view.click_in_transcript("Switch account");
    until("the switch", || {
        sent.borrow().iter().any(|c| {
            matches!(
                c,
                CommandBody::SwitchAccount { account_id, .. } if account_id.as_str() == "claude-alt"
            )
        })
    });
}

#[gtk::test]
fn the_inspector_lists_each_turns_moments_and_the_sessions_numbers() {
    let (window, _) = open("failed");
    let inspector = window.session_view().open_inspector();
    let events = inspector.event_texts();
    for wanted in [
        "2 turns",
        "Turn 2",
        "Good. Now document the endpoint in the README.",
        "Failed · usage limit reached · resets 5:20pm (Europe/Vilnius)",
        "Turn 1",
        "Add a health endpoint and test it.",
    ] {
        assert!(has(&events, wanted), "{wanted} in {events:?}");
    }
    let stats = inspector.stat_texts();
    for wanted in [
        "Turns",
        "Prompts",
        "1 done · 0 stopped · 1 failed",
        "Machine",
        "box",
    ] {
        assert!(has(&stats, wanted), "{wanted} in {stats:?}");
    }
}

/// A window showing the api session at `moment`, whose machine answers `get_attachment` with
/// the demo artifacts.
fn open_with_artifacts(name: &str) -> (MainWindow, Rc<RefCell<Vec<CommandBody>>>) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |_, command| {
        let reply = match &command {
            CommandBody::GetAttachment { attachment_id, .. } => {
                crate::screenshots::artifact_data(attachment_id)
            }
            _ => Ok(CommandResult::Applied),
        };
        log.borrow_mut().push(command);
        Box::pin(async move { reply })
    }));
    let (status, update) = moment(name);
    window.show_machines(&machines(status));
    window.apply(&api(), &update);
    window.open(&api());
    (window, sent)
}

#[gtk::test]
fn an_artifact_is_a_card_whose_viewer_steps_through_them_and_zooms() {
    let (window, sent) = open_with_artifacts("artifacts");
    window.present();
    let view = window.session_view();
    let texts = view.transcript_texts();
    for wanted in [
        "Inspector stats after the change",
        "PNG · 96 KB · Public link",
        "Test run",
        "LOG · 170 B · No public link",
        "Open",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // Open in browser and Open are each card's buttons; the rest are in its menu, and the
    // private log has no link to copy.
    assert!(!has(&texts, "Download"), "Download in {texts:?}");
    assert_eq!(
        view.transcript_button("Open in browser")
            .action_name()
            .as_deref(),
        Some("artifact.browse")
    );
    assert_eq!(
        view.transcript_menus(),
        [vec!["Download", "Copy link"], vec!["Download"]]
    );
    // Each is fetched once, the log's first lines shown on its card.
    until("the log's lines", || {
        has(&view.transcript_texts(), "test api::health ... ok")
    });
    let fetched = || {
        sent.borrow()
            .iter()
            .filter(|c| matches!(c, CommandBody::GetAttachment { .. }))
            .count()
    };
    assert_eq!(fetched(), 2);

    view.transcript_button("Open in the viewer").emit_clicked();
    until("the viewer", || view.viewer().is_some());
    let viewer = view.viewer().expect("the viewer");
    assert_eq!(
        viewer.title(),
        (
            "Inspector stats after the change".to_owned(),
            "PNG · 96 KB".to_owned()
        )
    );
    // The first of two: it steps on, not back; a picture zooms.
    assert_eq!(viewer.buttons(), (false, true, true));
    viewer.zoom(crate::artifacts::Zoom::Scale(1.0));
    assert_eq!(viewer.percent(), "100%");
    viewer.zoom(crate::artifacts::Zoom::larger(1.0));
    assert_eq!(viewer.percent(), "110%");
    viewer.step(1);
    assert_eq!(
        viewer.title(),
        (
            "Test run".to_owned(),
            format!("LOG · {} B", crate::screenshots::TEST_LOG.len())
        )
    );
    assert_eq!(viewer.buttons(), (true, false, false));
    assert_eq!(fetched(), 2, "the viewer fetches none again");
    // Save As is Shift+Ctrl+S, as GNOME has it; Ctrl+S is Save.
    let keys = viewer.shortcut_keys();
    assert!(keys.iter().any(|k| k == "<Shift><Control>s"), "{keys:?}");
    assert!(!keys.iter().any(|k| k == "<Control>s"), "{keys:?}");
    viewer.dialog().close();
    settle(Duration::from_millis(100));
    assert!(view.viewer().is_none());
}

#[gtk::test]
fn a_sub_agent_is_a_card_whose_page_shows_its_task_transcript_and_result() {
    let (window, _) = open("subagents");
    let view = window.session_view();
    let texts = view.transcript_texts();
    for wanted in [
        "Find the health route",
        "Completed",
        "Read the load balancer config",
        "Working",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // Its own items show on its page, not in the conversation.
    assert!(!has(&texts, "Searching for the router."), "{texts:?}");

    view.transcript_button("Open sub-agent: Find the health route")
        .emit_clicked();
    until("the page", || view.agent_page().is_some());
    let page = view.agent_page().expect("the page");
    let texts = page.texts();
    for wanted in [
        "Explore",
        "haiku",
        "Find the health route",
        "Completed",
        "28s",
        "Task",
        "Look through src/ for where the router is built",
        "Transcript",
        "Searching for the router.",
        "\"Router::new\" in src",
        "Result",
        "The router is built in",
        "The parent conversation manages this agent.",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    page.dialog().close();
    settle(Duration::from_millis(100));

    view.transcript_button("Open sub-agent: Read the load balancer config")
        .emit_clicked();
    until("the page", || view.agent_page().is_some());
    let texts = view.agent_page().expect("the page").texts();
    for wanted in [
        "Running",
        "Waiting for the agent’s first message…",
        "Working. The result appears here when the agent finishes.",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
}

/// The api session, which `dev` prompted, on a machine whose people are `people`.
pub fn acted_for(people: &'static [&'static str]) -> MainWindow {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_sender(Rc::new(move |_, command| {
        let reply = if command == CommandBody::ListPeople {
            let people: Vec<serde_json::Value> = people
                .iter()
                .map(|id| {
                    serde_json::json!({
                        "person_id": id, "name": id, "role": "member",
                        "passkeys": [], "devices": [],
                    })
                })
                .collect();
            serde_json::from_value(serde_json::json!({ "type": "people", "people": people }))
                .expect("the people")
        } else {
            CommandResult::Applied
        };
        Box::pin(async move { Ok(reply) })
    }));
    let (status, update) = moment("chat");
    window.show_machines(&machines(status));
    window.apply(&api(), &update);
    window.open(&api());
    window
}

#[gtk::test]
fn the_acts_for_banner_says_when_the_agents_act_for_someone_gone() {
    let window = acted_for(&["alice"]);
    let view = window.session_view();
    until("the machine's people", || view.acts_for_banner().is_some());
    assert_eq!(
        view.acts_for_banner().as_deref(),
        Some(
            "These agents act for someone who is no longer on box. Send a prompt and they act for \
             you."
        )
    );
    let window = acted_for(&["alice", "dev"]);
    settle(Duration::from_millis(100));
    assert_eq!(window.session_view().acts_for_banner(), None);
}

#[gtk::test]
fn a_dollar_in_the_prompt_offers_the_sessions_skills() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |_, command| {
        log.borrow_mut().push(command);
        Box::pin(async { Ok(CommandResult::Applied) })
    }));
    let (status, update) = moment("chat");
    let mut fleet = machines(status);
    let skill = |name: &str| herder_protocol::SessionSkill {
        name: name.to_owned(),
        description: format!("About {name}"),
        source: herder_protocol::SkillSource::Library,
        path: None,
    };
    fleet[0].session_skills.insert(
        SessionId::new("s-api"),
        vec![skill("review-pr"), skill("deploy"), skill("prereview")],
    );
    window.show_machines(&fleet);
    window.apply(&api(), &update);
    window.open(&api());
    let view = window.session_view();
    assert_eq!(view.skills_offered(), None);
    view.append_prompt("Please $rev");
    assert_eq!(
        view.skills_offered(),
        Some(vec!["review-pr".to_owned(), "prereview".to_owned()])
    );
    // Return picks the first rather than sending.
    view.press_in_prompt(gtk::gdk::Key::Return);
    assert_eq!(view.prompt(), "Please $review-pr ");
    assert_eq!(view.skills_offered(), None);
    assert!(
        sent.borrow()
            .iter()
            .all(|c| !matches!(c, CommandBody::SendPrompt { .. }))
    );
    view.append_prompt("$");
    assert_eq!(view.skills_offered().map(|s| s.len()), Some(3));
    view.press_in_prompt(gtk::gdk::Key::Escape);
    assert_eq!(view.skills_offered(), None);
}

/// A window over the demo fleet with the api project on `box`, whose machine creates
/// `s-new` and lists `listing`'s folders; the commands it was sent.
fn drafting() -> (MainWindow, Rc<RefCell<Vec<CommandBody>>>) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |_, command| {
        log.borrow_mut().push(command.clone());
        Box::pin(async move {
            Ok(match command {
                CommandBody::CreateSession { .. } => CommandResult::SessionCreated {
                    session_id: SessionId::new("s-new"),
                },
                CommandBody::ListDirectory { path } => listing(path),
                _ => CommandResult::Applied,
            })
        })
    }));
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0]
        .projects
        .push(crate::lists::tests::project("p-api", "api"));
    window.show_machines(&fleet);
    (window, sent)
}

#[gtk::test]
fn a_draft_starts_its_session_with_the_picked_mode_then_sends_the_first_message() {
    let (window, sent) = drafting();
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: Some(herder_protocol::ProjectId::new("p-api")),
    });
    assert!(window.shows_draft());
    let page = window.draft_page();
    let texts = page.texts();
    for wanted in [
        "What should we build in",
        "box/api",
        "Full access",
        "claude-opus-5-6",
        "box",
        // The Claude account with the most room left.
        "Claude (personal)",
        "New worktree",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    page.pick("mode", "ask");
    page.pick("account", "codex-work");
    assert!(has(&page.texts(), "Codex default"), "{:?}", page.texts());
    page.start_with("Add a health endpoint");
    until("the prompt", || sent.borrow().len() == 2);
    let sent = sent.borrow();
    assert!(
        matches!(
            &sent[0],
            CommandBody::CreateSession {
                project_id: Some(project),
                chat: false,
                account_id: Some(account),
                model: None,
                permission_mode: Some(PermissionMode::Ask),
                ..
            } if project.as_str() == "p-api" && account.as_str() == "codex-work"
        ),
        "{:?}",
        sent[0]
    );
    assert!(matches!(
        &sent[1],
        CommandBody::SendPrompt { session_id, text, .. }
            if session_id.as_str() == "s-new" && text == "Add a health endpoint"
    ));
}

#[gtk::test]
fn a_chat_draft_asks_anything_and_a_machine_without_accounts_says_so() {
    let (window, sent) = drafting();
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0].accounts.clear();
    window.show_machines(&fleet);
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: None,
    });
    let page = window.draft_page();
    assert!(has(&page.texts(), "Ask anything"));
    assert!(!has(&page.texts(), "New worktree"));
    page.start_with("hello");
    assert!(
        has(&page.texts(), "box has no accounts yet."),
        "{:?}",
        page.texts()
    );
    assert!(sent.borrow().is_empty());
}

#[gtk::test]
fn a_draft_opened_before_its_machines_accounts_come_starts_on_them() {
    let (window, sent) = drafting();
    let mut fleet = machines(SessionStatus::Idle);
    let accounts = std::mem::take(&mut fleet[0].accounts);
    window.show_machines(&fleet);
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: None,
    });
    // The hub's logins come once the machine has fetched them.
    fleet[0].accounts = accounts;
    window.show_machines(&fleet);
    let page = window.draft_page();
    assert!(has(&page.texts(), "claude-opus-5-6"), "{:?}", page.texts());
    page.start_with("hello");
    until("the session", || !sent.borrow().is_empty());
    assert!(matches!(
        &sent.borrow()[0],
        CommandBody::CreateSession {
            provider: Some(herder_protocol::Provider::Claude),
            ..
        }
    ));
}

/// [`drafting`]'s fleet with a hub, `hub`, over `box`, that the person `p1` is on.
fn with_hub(fleet: &mut Vec<herder_client_core::Machine>) {
    let mut hub = crate::lists::tests::machine("hub", "hub", Vec::new());
    hub.hosts = vec![herder_protocol::FleetHost {
        addresses: Vec::new(),
        fingerprint: None,
        host_id: HostId::new("h1"),
        host_name: "box".into(),
        online: true,
        last_seen: herder_protocol::Timestamp::UNIX_EPOCH,
        usage: None,
        relay: false,
    }];
    hub.person_id = Some(herder_protocol::PersonId::new("p1"));
    fleet.push(hub);
}

fn placement(state: herder_protocol::PlacementState) -> herder_protocol::Placement {
    herder_protocol::Placement {
        placement_id: herder_protocol::PlacementId::new("pl1"),
        person_id: herder_protocol::PersonId::new("p1"),
        project_id: herder_protocol::ProjectId::new("p-api"),
        provider: herder_protocol::Provider::Claude,
        needs: Vec::new(),
        requested_at: herder_protocol::Timestamp::UNIX_EPOCH,
        state,
    }
}

#[gtk::test]
fn a_draft_on_the_best_machine_waits_with_why_cancels_and_opens_once_placed() {
    use herder_protocol::{PlacementState, WaitReason};
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host, command| {
        // The hub's personal agent is asked for on its own; this test follows the placement.
        if !matches!(command, CommandBody::GetPersonalAgent) {
            log.borrow_mut().push((host, command.clone()));
        }
        Box::pin(async move {
            Ok(match command {
                CommandBody::PlaceSession { .. } => CommandResult::Placement {
                    placement: placement(PlacementState::Waiting {
                        reason: WaitReason::NotCloned,
                        message: "no online machine has api cloned".into(),
                    }),
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0]
        .projects
        .push(crate::lists::tests::project("p-api", "api"));
    with_hub(&mut fleet);
    window.show_machines(&fleet);
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: Some(herder_protocol::ProjectId::new("p-api")),
    });
    let page = window.draft_page();
    page.pick_best();
    for wanted in ["Best machine", "Any Claude account"] {
        assert!(has(&page.texts(), wanted), "{wanted} in {:?}", page.texts());
    }
    page.start_with("Add a health endpoint");
    until("the request", || !sent.borrow().is_empty());
    assert!(
        matches!(
            &sent.borrow()[0],
            (host, CommandBody::PlaceSession { spec })
                if host.as_str() == "hub"
                    && spec.project_id.as_str() == "p-api"
                    && spec.provider == herder_protocol::Provider::Claude
                    && spec.prompt.as_deref() == Some("Add a health endpoint")
        ),
        "{:?}",
        sent.borrow()[0]
    );
    until("why it waits", || {
        has(&page.texts(), "Waiting: no online machine has api cloned")
    });

    // Cancelled, the prompt comes back to send again.
    page.cancel();
    until("the cancel", || sent.borrow().len() == 2);
    assert!(matches!(
        &sent.borrow()[1],
        (_, CommandBody::CancelPlacement { placement_id }) if placement_id.as_str() == "pl1"
    ));
    until("the prompt back", || {
        has(&page.texts(), "What should we build in")
    });

    // Asked again, the hub's placements carry it to the session, which opens.
    page.start_with("Add a health endpoint");
    until("why it waits", || has(&page.texts(), "Waiting:"));
    fleet[1].placements = vec![placement(PlacementState::Starting {
        host_id: HostId::new("h1"),
    })];
    window.show_machines(&fleet);
    assert!(
        has(&page.texts(), "Starting a session on box…"),
        "{:?}",
        page.texts()
    );
    fleet[1].placements = vec![placement(PlacementState::Placed {
        host_id: HostId::new("h1"),
        session_id: SessionId::new("s-api"),
    })];
    window.show_machines(&fleet);
    assert!(!window.shows_draft());
    assert_eq!(
        window.session_view().key().map(|k| k.session_id),
        Some(SessionId::new("s-api"))
    );
}

#[gtk::test]
fn a_projects_draft_is_on_the_best_machine_while_a_hub_is_connected() {
    adw::init().expect("libadwaita initializes");
    let (window, sent) = drafting();
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0]
        .projects
        .push(crate::lists::tests::project("p-api", "api"));
    with_hub(&mut fleet);
    window.show_machines(&fleet);
    let draft = crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: Some(herder_protocol::ProjectId::new("p-api")),
    };
    window.open_draft(draft.clone());
    let page = window.draft_page();
    // Nothing picked: the hub places it, so only the prompt is typed.
    for wanted in ["Best machine", "Any Claude account"] {
        assert!(has(&page.texts(), wanted), "{wanted} in {:?}", page.texts());
    }
    page.start_with("Add a health endpoint");
    let asked = |sent: &[CommandBody], placed: bool| {
        sent.iter().any(|command| match command {
            CommandBody::PlaceSession { .. } => placed,
            CommandBody::CreateSession { .. } => !placed,
            _ => false,
        })
    };
    until("the request", || asked(&sent.borrow(), true));
    assert!(!asked(&sent.borrow(), false), "{:?}", sent.borrow());

    // Picking a machine stays possible, and starts it there.
    sent.borrow_mut().clear();
    window.open_draft(draft);
    let page = window.draft_page();
    page.pick("machine", "h1");
    assert!(!has(&page.texts(), "Best machine"), "{:?}", page.texts());
    page.start_with("Add a health endpoint");
    until("the session", || asked(&sent.borrow(), false));
    assert!(!asked(&sent.borrow(), true), "{:?}", sent.borrow());

    // A chat has no Best machine: placement needs a project.
    sent.borrow_mut().clear();
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: None,
    });
    let page = window.draft_page();
    assert!(!has(&page.texts(), "Best machine"), "{:?}", page.texts());
}

#[gtk::test]
fn a_request_still_waiting_shows_again_when_its_draft_opens() {
    adw::init().expect("libadwaita initializes");
    let (window, _) = drafting();
    let mut fleet = machines(SessionStatus::Idle);
    fleet[0]
        .projects
        .push(crate::lists::tests::project("p-api", "api"));
    with_hub(&mut fleet);
    fleet[1].placements = vec![placement(herder_protocol::PlacementState::Waiting {
        reason: herder_protocol::WaitReason::NoRoom,
        message: "every Claude account is at its limit".into(),
    })];
    window.show_machines(&fleet);
    window.open_draft(crate::draft::Draft {
        host_id: HostId::new("h1"),
        project_id: Some(herder_protocol::ProjectId::new("p-api")),
    });
    let texts = window.draft_page().texts();
    assert!(
        has(&texts, "Waiting: every Claude account is at its limit"),
        "{texts:?}"
    );
    assert!(has(&texts, "Best machine"), "{texts:?}");
}

/// A folder of `/home/dev` as its machine lists it: a file, a folder and a repository.
fn listing(path: String) -> CommandResult {
    CommandResult::Directory {
        path: if path == "~" {
            "/home/dev".to_owned()
        } else {
            path
        },
        entries: ["notes.txt", "Archive", "api"]
            .into_iter()
            .map(|name| herder_protocol::DirectoryEntry {
                name: name.to_owned(),
                is_dir: name != "notes.txt",
                is_repo: name == "api",
            })
            .collect(),
    }
}

#[gtk::test]
fn the_folder_browser_lists_repositories_first_opens_folders_and_picks_repositories() {
    adw::init().expect("libadwaita initializes");
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    let sender: crate::session_view::Sender = Rc::new(move |_, command| {
        log.borrow_mut().push(command.clone());
        Box::pin(async move {
            Ok(match command {
                CommandBody::ListDirectory { path } => listing(path),
                _ => CommandResult::Applied,
            })
        })
    });
    let entry = gtk::Entry::new();
    let browser = crate::folders::FolderBrowser::new(sender, HostId::new("h1"), &entry);
    until("the home folder", || entry.text() == "/home/dev");
    assert_eq!(browser.names(), ["api (repository)", "Archive"]);
    browser.activate("api");
    assert_eq!(entry.text(), "/home/dev/api");
    browser.activate("Archive");
    until("the archive", || entry.text() == "/home/dev/Archive");
    // Typing the start of a name shows the folders it starts.
    entry.set_text("/home/dev/Archive/ap");
    assert_eq!(browser.names(), ["api (repository)"]);
    let listed: Vec<String> = sent
        .borrow()
        .iter()
        .filter_map(|c| match c {
            CommandBody::ListDirectory { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(listed, ["~", "/home/dev/Archive"]);
}

#[gtk::test]
fn passage_comments_reach_the_session_composer() {
    fn comment_label(widget: &gtk::Widget) -> Option<gtk::Label> {
        if let Some(label) = widget.downcast_ref::<gtk::Label>()
            && label.extra_menu().is_some()
        {
            return Some(label.clone());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(label) = comment_label(&current) {
                return Some(label);
            }
            child = current.next_sibling();
        }
        None
    }
    let (window, sent) = open("chat");
    crate::theme::load();
    window.present();
    window.set_size(1100, 800);
    settle(Duration::from_millis(250));
    let view = window.session_view();
    view.type_prompt("Please revise.");
    let buffer = view.prompt_buffer();
    buffer.set_enable_undo(true);
    buffer.place_cursor(&buffer.iter_at_offset(6));
    let assistant = view
        .transcript_widget("assistant")
        .expect("assistant reply");
    let label = comment_label(&assistant).expect("commentable text");
    label.select_region(0, 7);
    let quote: String = label.text().chars().take(7).collect();
    crate::passage_comment::open_selection_menu(&label);
    label
        .activate_action("passage.comment", None)
        .expect("comment action");
    settle(Duration::from_millis(250));
    let dialog = window
        .root()
        .visible_dialog()
        .and_downcast::<adw::AlertDialog>()
        .expect("editor");
    let entry = dialog
        .extra_child()
        .and_downcast::<gtk::Entry>()
        .expect("field");
    entry.set_text("Please explain this passage.");
    dialog.emit_by_name::<()>("response", &[&"add"]);
    dialog.close();
    settle(Duration::from_millis(250));
    assert_eq!(
        view.prompt(),
        format!("> {quote}\n\nPlease explain this passage.\n\nPlease revise.")
    );
    assert_eq!(
        buffer.cursor_position(),
        6 + format!("> {quote}\n\nPlease explain this passage.\n\n")
            .chars()
            .count() as i32
    );
    assert!(buffer.can_undo());
    buffer.undo();
    assert_eq!(view.prompt(), "Please revise.");
    buffer.redo();
    assert_eq!(
        view.prompt(),
        format!("> {quote}\n\nPlease explain this passage.\n\nPlease revise.")
    );
    if let Ok(dir) = std::env::var("HERDER_SCREENSHOT_DIR") {
        crate::screenshots::capture(
            &window.root(),
            &std::path::Path::new(&dir).join("passage-comments-linux.png"),
        );
    }
    let a_draft = view.prompt();
    let a_cursor = buffer.cursor_position();
    let other = SessionKey {
        host_id: api().host_id,
        session_id: SessionId::new("s-docs"),
    };
    window.open(&other);
    assert_eq!(view.key(), Some(other.clone()));
    assert_eq!(view.prompt(), "");
    assert!(!buffer.can_undo());
    view.append_prompt("Only for B");
    view.press_in_prompt(gdk::Key::Return);
    assert!(sent.borrow().iter().any(|command| matches!(command,
        CommandBody::SendPrompt { session_id, text, .. } if session_id == &other.session_id && text == "Only for B"
    )));
    window.open(&api());
    assert_eq!(view.prompt(), a_draft);
    assert_eq!(buffer.cursor_position(), a_cursor);
    window.root().close();
}

/// Hub as the Mac app's screenshots have it: herder-hub-0 backing up trash-can-01, caught up,
/// and work-mbp, 6 h behind; trash-can-01 on an older herder with older CLIs and a signed-out
/// account; draugelis offline, syncing to no hub. You are on all of them.
pub fn hub_fleet() -> Vec<herder_client_core::Machine> {
    use crate::lists::tests::{head, machine, project};
    use herder_client_core::ConnectionState;
    use herder_protocol::{PersonId, Role};
    let now = Timestamp::now();
    let ago = |seconds: i64| {
        Timestamp::from_second(now.as_second() - seconds)
            .expect("a time")
            .to_string()
    };
    let session = |id: &str, host: &str, project: &str, status: SessionStatus| {
        let mut head = head(id, Some(project));
        head.host_id = Some(HostId::new(host));
        head.status = status;
        head
    };
    let mut hub = machine(
        "herder-hub-0",
        "herder-hub-0",
        vec![
            session("s1", "trash-can-01", "p-trip1", SessionStatus::Running),
            session("s2", "trash-can-01", "p-trip1", SessionStatus::Idle),
            session("s3", "trash-can-01", "p-trip1", SessionStatus::Archived),
            session("s4", "trash-can-01", "p-herder", SessionStatus::Archived),
            session("s5", "work-mbp", "p-herder", SessionStatus::Idle),
            session("s6", "work-mbp", "p-herder", SessionStatus::Archived),
            session("s7", "work-mbp", "p-trip1", SessionStatus::Archived),
        ],
    );
    hub.projects = vec![project("p-trip1", "trip1"), project("p-herder", "herder")];
    hub.hosts = serde_json::from_value(serde_json::json!([
        { "host_id": "trash-can-01", "host_name": "trash-can-01", "online": true, "last_seen": ago(60) },
        { "host_id": "work-mbp", "host_name": "work-mbp", "online": false, "last_seen": ago(6 * 3600 + 120) },
    ]))
    .expect("hosts");
    hub.hub = Some(
        serde_json::from_value(serde_json::json!({
            "sessions": 7, "events": 4210, "storage_bytes": 245_000_000_u64,
            "hosts": [
                { "host_id": "trash-can-01", "sessions": 4, "events": 2400, "last_event_at": ago(182), "lag_ms": 2000 },
                { "host_id": "work-mbp", "sessions": 3, "events": 1810, "last_event_at": ago(6 * 3600 + 200), "lag_ms": 3000 },
            ],
        }))
        .expect("a hub status"),
    );
    let providers = |claude: &str, codex: &str| -> Vec<herder_protocol::ProviderStatus> {
        serde_json::from_value(serde_json::json!([
            { "provider": "claude", "installed": true, "version": format!("{claude} (Claude Code)"), "latest_version": "2.1.14", "can_install": true, "can_update": true },
            { "provider": "codex", "installed": true, "version": format!("codex-cli {codex}"), "latest_version": "0.98.0", "can_install": true, "can_update": true },
        ]))
        .expect("providers")
    };
    let mut can = machine("trash-can-01", "trash-can-01", Vec::new());
    can.herder_version = Some("0.20.0".to_owned());
    can.providers = providers("2.1.9", "0.97.0");
    can.accounts = serde_json::from_value(serde_json::json!([
        { "account_id": "claude-ops", "provider": "claude", "label": "ops", "usage": [], "needs_login": ago(3600) },
    ]))
    .expect("accounts");
    let mut work = machine("work-mbp", "work-mbp", Vec::new());
    work.herder_version = Some("0.21.0".to_owned());
    work.providers = providers("2.1.14", "0.98.0");
    let mut draugelis = machine("draugelis", "draugelis", Vec::new());
    draugelis.connection = ConnectionState::Disconnected {
        error: "asleep".to_owned(),
    };
    let mut fleet = vec![hub, can, work, draugelis];
    for machine in &mut fleet {
        machine.role = Some(Role::Owner);
        machine.person_id = Some(PersonId::new("me"));
    }
    fleet
}

/// What the machines of [`hub_fleet`] say of their people: you, on a Linux app and an iPhone
/// on both machines, and a teammate.
pub fn hub_people(host_id: &HostId) -> CommandResult {
    let device = |id: &str, client: &str| serde_json::json!({ "device_id": format!("{id}-{host_id}"), "client": client, "paired_at": "2026-11-01T00:00:00Z", "online": true });
    CommandResult::People {
        people: serde_json::from_value(serde_json::json!([
            { "person_id": "me", "name": "Robin", "role": "owner", "passkeys": [],
              "devices": [device("gtk", "herder-gtk/0.27.4"), device("ios", "herder-ios/0.27.4")] },
            { "person_id": "sam", "name": "Sam", "role": "member", "passkeys": [], "devices": [] },
        ]))
        .expect("people"),
    }
}

/// What the machines of [`hub_fleet`] answer: their people; the hub's secrets, a set granted
/// to trash-can-01 and an empty one, and their latest fetch.
pub fn hub_answers(host_id: &HostId, command: &CommandBody) -> Result<CommandResult, String> {
    Ok(match command {
        CommandBody::ListPeople => hub_people(host_id),
        CommandBody::ListSecrets => CommandResult::Secrets {
            sets: serde_json::from_value(serde_json::json!([
                { "name": "prod", "hosts": ["trash-can-01"] },
                { "name": "staging", "hosts": [] },
            ]))
            .expect("sets"),
            secrets: serde_json::from_value(serde_json::json!([
                { "set": "prod", "name": "STRIPE_KEY", "description": "Charges in production", "updated_at": "2026-11-30T10:00:00Z" },
                { "set": "prod", "name": "DATABASE_URL", "description": "The production database", "updated_at": "2026-11-12T09:00:00Z" },
            ]))
            .expect("secrets"),
        },
        CommandBody::ListSecretAudit { .. } => CommandResult::SecretAudit {
            entries: serde_json::from_value(serde_json::json!([
                { "id": 1, "at": "2026-12-01T10:00:00Z", "host_id": "trash-can-01", "purpose": "deploy", "set": "prod", "name": "STRIPE_KEY" },
            ]))
            .expect("entries"),
        },
        other => remote_answers(other)?,
    })
}

/// The buttons labelled `label` anywhere in the window, in order.
fn buttons(window: &MainWindow, label: &str) -> Vec<gtk::Button> {
    let mut found: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut found);
    found.retain(|button| button.label().as_deref() == Some(label) && button.is_mapped());
    found
}

#[gtk::test]
fn hub_says_what_needs_you_the_updates_and_your_devices() {
    adw::init().expect("libadwaita initializes");
    // Pages come and go at once: without a frame clock a popped page stays mid-animation,
    // and opening the next machine page would clash with its tag.
    // Tests may share the process: animations come back on when this one ends.
    struct Still(Option<gtk::Settings>);
    impl Drop for Still {
        fn drop(&mut self) {
            if let Some(settings) = &self.0 {
                settings.set_gtk_enable_animations(true);
            }
        }
    }
    let still = Still(gtk::Settings::default());
    if let Some(settings) = &still.0 {
        settings.set_gtk_enable_animations(false);
    }
    let window = MainWindow::new(None);
    let sent: Rc<RefCell<Vec<(HostId, CommandBody)>>> = Rc::default();
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        log.borrow_mut().push((host_id.clone(), command.clone()));
        Box::pin(async move { hub_answers(&host_id, &command) })
    }));
    let ops = Rc::new(RefCell::new(Vec::new()));
    window.set_ops(Rc::new(RemoteOps(Rc::clone(&ops))));
    window.show_machines(&hub_fleet());
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    until("the updates", || {
        settle(Duration::from_millis(10));
        has(&window.hub_texts(), "Updates")
    });
    let in_order = |order: &[&str]| {
        let texts = window.hub_texts();
        let at = |wanted: &str| {
            texts
                .iter()
                .position(|text| text == wanted)
                .unwrap_or_else(|| panic!("{wanted} in {texts:?}"))
        };
        let places: Vec<usize> = order.iter().map(|wanted| at(wanted)).collect();
        assert!(places.is_sorted(), "{order:?} in order in {texts:?}");
    };
    // Overview: what needs you first, then the hub, what Hub holds, remote access and the
    // updates.
    assert!(
        has(&window.hub_texts(), "1 needs you"),
        "the header's count in {:?}",
        window.hub_texts()
    );
    in_order(&[
        "Needs you",
        "Claude · ops is signed out on trash-can-01",
        "Sessions there can’t use it until it signs in again.",
        "Sign in…",
        "This hub",
        "herder-hub-0",
        "In this hub",
        "Devices",
        "Machines",
        "Providers",
        "Remote access",
        "Updates",
        "herder 0.21.0 is out",
        "trash-can-01 runs 0.20.0.",
        "Claude and Codex have updates",
        "On trash-can-01.",
        "Update all",
    ]);
    // Machines, Devices and Providers each have a section; Overview's rows open them.
    let open_section = |title: &str| {
        window
            .hub_rows()
            .into_iter()
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("Overview's {title} row"))
            .emit_activate();
        settle(Duration::from_millis(20));
    };
    open_section("Machines");
    in_order(&[
        "Hub and machines",
        "herder-hub-0",
        "Other machines",
        "draugelis",
    ]);
    assert!(!has(&window.hub_texts(), "Updates"));
    window.hub_section_for_test(crate::hub::Section::Overview);
    settle(Duration::from_millis(20));
    open_section("Devices");
    in_order(&[
        "Your devices",
        "Linux",
        "On 3 machines",
        "This device",
        "iPhone",
        "Add a device…",
    ]);
    // The switcher's own buttons switch too, and follow Overview's rows.
    let mut toggles: Vec<gtk::ToggleButton> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut toggles);
    let toggle = |label: &str| {
        toggles
            .iter()
            .find(|toggle| toggle.label().as_deref() == Some(label) && toggle.is_mapped())
            .unwrap_or_else(|| panic!("the switcher's {label}"))
            .clone()
    };
    assert!(toggle("Devices").is_active());
    toggle("Overview").set_active(true);
    settle(Duration::from_millis(20));
    open_section("Providers");
    assert!(toggle("Providers").is_active() && !toggle("Overview").is_active());
    let providers = crate::hub::provider_accounts(&hub_fleet());
    assert!(!providers.is_empty(), "the fleet has accounts");
    let (label, _) = &providers[0].accounts[0];
    // Checked without printing the account: it is a login's label.
    let texts = window.hub_texts();
    let heading = texts.iter().position(|t| t == "Provider accounts");
    let row = texts.iter().position(|t| t == label);
    assert!(
        matches!((heading, row), (Some(heading), Some(row)) if heading < row),
        "Providers lists the first account under its heading"
    );
    toggle("Overview").set_active(true);
    settle(Duration::from_millis(20));

    // Update updates herder when the machine is idle; Update all each CLI that can be.
    buttons(&window, "Update")[0].emit_clicked();
    buttons(&window, "Update all")[0].emit_clicked();
    settle(Duration::from_millis(50));
    assert!(sent.borrow().iter().any(|(host, command)| {
        *host == HostId::new("trash-can-01")
            && *command
                == CommandBody::UpdateDaemon {
                    when: herder_protocol::UpdateWhen::Idle,
                }
    }));
    assert_eq!(
        *ops.borrow(),
        ["install claude trash-can-01", "install codex trash-can-01"]
    );
    // Sign in… opens the account's machine.
    buttons(&window, "Sign in…")[0].emit_clicked();
    settle(Duration::from_millis(50));
    assert!(has(&window.hub_texts(), "trash-can-01"));
    assert!(!has(&window.hub_texts(), "Needs you"));
    // An account's row opens its machine's page.
    window.hub_pop_to_root_for_test();
    settle(Duration::from_millis(20));
    toggle("Providers").set_active(true);
    settle(Duration::from_millis(20));
    window
        .hub_rows()
        .into_iter()
        .find(|row| row.title() == label.as_str())
        .expect("the account's row")
        .emit_activate();
    settle(Duration::from_millis(50));
    assert!(has(&window.hub_texts(), &providers[0].machine));
    assert!(!has(&window.hub_texts(), "Provider accounts"));
}

#[gtk::test]
fn a_hubs_page_says_how_current_each_host_is_and_keeps_its_secrets() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent: Rc<RefCell<Vec<CommandBody>>> = Rc::default();
    let log = Rc::clone(&sent);
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        log.borrow_mut().push(command.clone());
        Box::pin(async move { hub_answers(&host_id, &command) })
    }));
    window.set_ops(Rc::new(RemoteOps(Rc::default())));
    window.show_machines(&hub_fleet());
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    settle(Duration::from_millis(50));
    window
        .hub_rows()
        .into_iter()
        .find(|row| row.title() == "herder-hub-0")
        .expect("the hub's row")
        .emit_activate();
    settle(Duration::from_millis(50));
    let texts = window.hub_texts();
    for wanted in [
        "herder-hub-0",
        "Connected · backing up 2 hosts · last batch 3 min. ago",
        "7 sessions",
        "2 idle",
        "4 archived",
        "245 MB",
        "Hosts",
        "trash-can-01",
        "Caught up",
        "trip1 3 · herder 1",
        "work-mbp",
        "6 h behind",
        "Why?",
        "herder 2 · trip1 1",
        "Remote access",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }

    // Secrets lists the sets, granted to hosts by switches, and the latest fetches.
    buttons(&window, "Secrets")[0].emit_clicked();
    until("the secrets", || {
        settle(Duration::from_millis(10));
        has(&window.hub_texts(), "STRIPE_KEY")
    });
    let texts = window.hub_texts();
    for wanted in [
        "prod",
        "Granted to",
        "trash-can-01",
        "Charges in production",
        "Recent access",
        "prod/STRIPE_KEY",
        "trash-can-01 · deploy",
        "New set",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let work = window
        .hub_rows()
        .into_iter()
        .find_map(|row| {
            row.downcast::<adw::SwitchRow>()
                .ok()
                .filter(|row| row.title() == "work-mbp")
        })
        .expect("work-mbp's switch");
    assert!(!work.is_active());
    work.set_active(true);
    settle(Duration::from_millis(50));
    assert!(sent.borrow().contains(&CommandBody::GrantSecretSet {
        set: "prod".to_owned(),
        host_id: HostId::new("work-mbp"),
        host_use: false,
        assertion: None,
    }));
    // A set's name is checked before it is sent.
    let entry = window
        .hub_rows()
        .into_iter()
        .find_map(|row| row.downcast::<adw::EntryRow>().ok())
        .expect("the new set's field");
    entry.set_text("Staging");
    buttons(&window, "Create")[0].emit_clicked();
    settle(Duration::from_millis(50));
    assert!(has(
        &window.hub_texts(),
        "A set's name is lowercase letters, digits and single hyphens"
    ));
    let entry = window
        .hub_rows()
        .into_iter()
        .find_map(|row| row.downcast::<adw::EntryRow>().ok())
        .expect("the new set's field");
    entry.set_text("staging");
    buttons(&window, "Create")[0].emit_clicked();
    settle(Duration::from_millis(50));
    assert!(sent.borrow().contains(&CommandBody::CreateSecretSet {
        set: "staging".to_owned(),
        assertion: None,
    }));
}

/// The link the fakes share: two machines of Robin's.
fn shared_link() -> herder_client_core::FleetLink {
    let machine = |name: &str, host: &str| herder_client_core::FleetMachine {
        hosts: vec![host.to_owned()],
        fingerprint: "ab".repeat(32),
        name: Some(name.to_owned()),
        host_id: None,
        pass: None,
    };
    herder_client_core::FleetLink {
        person: herder_client_core::FleetPerson {
            name: "Robin".to_owned(),
            passkeys: vec!["cHJvYmU".to_owned()],
        },
        machines: vec![
            machine("herder-hub-0", "10.0.4.17:7878"),
            machine("trash-can-01", "10.0.4.18:7878"),
        ],
    }
}

/// The row titled `title` anywhere in the window, Hub's Add menu included.
fn action_row(window: &MainWindow, title: &str) -> adw::ActionRow {
    let mut rows: Vec<adw::ActionRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut rows);
    rows.into_iter()
        .find(|row| row.title() == title)
        .unwrap_or_else(|| panic!("a row {title}"))
}

#[gtk::test]
fn hubs_add_shows_a_device_of_yours_the_fleet_code_and_link() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        Box::pin(async move { hub_answers(&host_id, &command) })
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    // Signed in as no person, this device has nothing to share.
    let mut strangers = hub_fleet();
    for machine in &mut strangers {
        machine.person_id = None;
    }
    window.show_machines(&strangers);
    window.pick_for_test(crate::lists::Section::Hub);
    window.root().present();
    settle(Duration::from_millis(50));
    let device = action_row(&window, "A device of yours");
    assert!(!device.is_sensitive());
    assert!(action_row(&window, "A machine").is_sensitive());

    window.show_machines(&hub_fleet());
    assert!(device.is_sensitive());
    device.emit_activate();
    settle(Duration::from_millis(100));
    let mut dialogs: Vec<adw::AlertDialog> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut dialogs);
    let dialog = dialogs.pop().expect("A device of yours");
    assert_eq!(
        dialog.heading().as_deref(),
        Some("Waiting for your new device…")
    );
    assert_eq!(
        dialog.body(),
        "On the new device, open herder and choose Set up from my other device."
    );
    let mut texts = Vec::new();
    crate::window::collect_labels_for_test(dialog.upcast_ref(), &mut texts);
    assert!(has(&texts, "Or scan this code"), "{texts:?}");
    assert!(
        has(&texts, &crate::add_device::note(2)),
        "what the code holds in {texts:?}"
    );
    // The code is the link's, drawn sharp on white.
    let mut images: Vec<gtk::Image> = Vec::new();
    crate::window::find_all_for_test(dialog.upcast_ref(), &mut images);
    let code = images
        .iter()
        .find(|image| image.storage_type() == gtk::ImageType::Paintable)
        .expect("the QR code");
    let texture = crate::add_device::qr_texture(&shared_link().to_string()).expect("a code");
    let shown = code.paintable().expect("drawn");
    assert_eq!(shown.intrinsic_width(), texture.width());
    assert!(dialog.is_response_enabled("copy"));
    assert_eq!(dialog.response_label("copy"), "Copy link");
    // Copy Link copies the link, and the code stays up.
    window.respond("copy");
    assert_eq!(dialog.response_label("copy"), "Copied");
    let copied = glib::MainContext::default()
        .block_on(dialog.clipboard().read_text_future())
        .expect("the clipboard")
        .map(|text| text.to_string());
    assert_eq!(copied, Some(shared_link().to_string()));
}

/// A hub's web artifacts as a fake hub answers for them: `settings` until set, managed by its
/// config file when `deployment`, a check that finds the storage's keys refused, and two
/// published artifacts.
pub(crate) fn web_artifacts_sender(
    sent: Rc<RefCell<Vec<(HostId, CommandBody)>>>,
    settings: herder_protocol::WebArtifactSettings,
    deployment: bool,
) -> crate::session_view::Sender {
    let settings = Rc::new(RefCell::new(settings));
    Rc::new(move |host_id: HostId, command: CommandBody| {
        sent.borrow_mut().push((host_id, command.clone()));
        let settings = Rc::clone(&settings);
        Box::pin(async move {
            if let CommandBody::SetWebArtifacts { settings: set } = &command {
                *settings.borrow_mut() = (**set).clone();
            }
            let web = || CommandResult::WebArtifacts {
                web_artifacts: Box::new(herder_protocol::WebArtifacts {
                    settings: settings.borrow().clone(),
                    deployment,
                    storage_keys: false,
                }),
            };
            Ok(match command {
                CommandBody::GetWebArtifacts | CommandBody::SetWebArtifacts { .. } => web(),
                CommandBody::CheckWebArtifacts { .. } => CommandResult::WebArtifactsCheck {
                    check: serde_json::from_value(serde_json::json!({
                        "https": { "ok": true,
                                   "message": "https://artifacts.example.com reaches this hub over HTTPS" },
                        "storage": { "ok": false,
                                     "message": "storage refused the hub's keys: they need to read, write and delete" },
                    }))
                    .expect("a check"),
                },
                CommandBody::ListPublishedArtifacts => CommandResult::PublishedArtifacts {
                    artifacts: vec![
                        serde_json::from_value(serde_json::json!({
                            "artifact_id": "art-plan", "title": "Quarterly plan",
                            "url": "https://artifacts.example.com/a/art-plan",
                            "latest_version_id": "ver-3", "versions": 3,
                            "updated_at": "2026-10-29T10:00:00Z",
                        }))
                        .expect("an artifact"),
                        serde_json::from_value(serde_json::json!({
                            "artifact_id": "art-latency", "title": "Latency by region",
                            "url": "https://artifacts.example.com/a/art-latency",
                            "latest_version_id": "ver-1", "versions": 1,
                            "updated_at": "2026-10-27T10:00:00Z",
                        }))
                        .expect("an artifact"),
                    ],
                },
                CommandBody::ListBots => CommandResult::Bots { bots: Vec::new() },
                _ => CommandResult::Applied,
            })
        })
    })
}

#[gtk::test]
fn integrations_lists_web_artifacts_and_sets_them_up() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    window.set_sender(web_artifacts_sender(
        Rc::clone(&sent),
        herder_protocol::WebArtifactSettings {
            enabled: false,
            listen: None,
            public_url: None,
            retention_days: None,
            storage: herder_protocol::WebArtifactStorage::Disk,
        },
        false,
    ));
    // home-hub is the user's; office-hub, where they are a member, is not listed.
    window.show_machines(&two_hubs());
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    // Off on the one hub of the user's: Set up opens its settings.
    let set_up = || {
        let row = window.integrations_row("Web artifacts")?;
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
        buttons
            .into_iter()
            .find(|b| b.label().as_deref() == Some("Set up"))
    };
    until("the web artifacts row's Set up", || set_up().is_some());
    set_up().expect("Set up").emit_clicked();
    until("the published artifact", || {
        has(&window.integrations_texts(), "Quarterly plan")
    });
    let texts = window.integrations_texts();
    for wanted in ["Links", "Storage", "Published", "3 versions · updated"] {
        assert!(
            texts.iter().any(|text| text.starts_with(wanted)),
            "{wanted} in {texts:?}"
        );
    }
    let page = window
        .integrations_page_for_test()
        .expect("the web artifacts page");
    entry(&page, "Public URL").set_text("https://artifacts.example.com");
    let mut switches: Vec<adw::SwitchRow> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut switches);
    switches
        .iter()
        .find(|row| row.title() == "Artifact links")
        .expect("the links switch")
        .set_active(true);
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut buttons);
    let apply = buttons
        .iter()
        .find(|b| b.label().as_deref() == Some("Apply"))
        .expect("Apply");
    assert!(apply.is_sensitive());
    apply.emit_clicked();
    settle(Duration::from_millis(50));
    let set = sent
        .borrow()
        .iter()
        .find_map(|(host, command)| match command {
            CommandBody::SetWebArtifacts { settings } if host == &HostId::new("home-hub") => {
                Some(settings.clone())
            }
            _ => None,
        })
        .expect("the settings set");
    assert!(set.enabled);
    assert_eq!(
        set.public_url.as_deref(),
        Some("https://artifacts.example.com")
    );
    // Back on Integrations, the row says they are on and where.
    window.integrations_pop_for_test();
    until("the row on", || {
        has(&window.integrations_texts(), "On · artifacts.example.com")
    });
}

/// Web artifacts are one row whatever number of hubs. A hub whose herder is too old to answer
/// is not counted: with one other hub left, the row opens its settings at once.
#[gtk::test]
fn integrations_lists_web_artifacts_once_without_too_old_hubs() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let serves = web_artifacts_sender(
        Rc::clone(&sent),
        herder_protocol::WebArtifactSettings {
            enabled: true,
            listen: None,
            public_url: Some("https://artifacts.example.com".to_owned()),
            retention_days: None,
            storage: herder_protocol::WebArtifactStorage::Disk,
        },
        false,
    );
    window.set_sender(Rc::new(move |host_id: HostId, command: CommandBody| {
        if host_id == HostId::new("office-hub") && matches!(command, CommandBody::GetWebArtifacts) {
            return Box::pin(async { Err(crate::app::NEWER_HERDER.to_owned()) });
        }
        serves(host_id, command)
    }));
    // Both hubs are the user's; office-hub's herder is too old.
    let mut machines = two_hubs();
    machines[1].role = Some(herder_protocol::Role::Owner);
    window.show_machines(&machines);
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    until("both hubs answered", || {
        let asked = |hub: &str| {
            sent.borrow().iter().any(|(host, c)| {
                host == &HostId::new(hub) && matches!(c, CommandBody::GetWebArtifacts)
            })
        };
        asked("home-hub") && has(&window.integrations_texts(), "On · artifacts.example.com")
    });
    settle(Duration::from_millis(50));
    let texts = window.integrations_texts();
    assert_eq!(
        texts.iter().filter(|t| *t == "Web artifacts").count(),
        1,
        "{texts:?}"
    );
    assert!(!has(&texts, crate::app::NEWER_HERDER), "{texts:?}");
    window
        .integrations_row("Web artifacts")
        .expect("the web artifacts row")
        .emit_activate();
    until("home-hub's settings", || {
        has(&window.integrations_texts(), "Quarterly plan")
    });
}

/// With several hubs of the user's, web artifacts open one row per hub. A hub with no hosts
/// says it is a hub only through a live connection, which goes with each drop and comes back
/// with each reconnect: its row stays, saying it can't be reached, rather than leave and come
/// back as the connection retries.
#[gtk::test]
fn a_hub_that_cannot_be_reached_stays_listed_steadily() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_sender(web_artifacts_sender(
        Rc::default(),
        herder_protocol::WebArtifactSettings {
            enabled: true,
            listen: None,
            public_url: Some("https://artifacts.example.com".to_owned()),
            retention_days: None,
            storage: herder_protocol::WebArtifactStorage::Disk,
        },
        false,
    ));
    let mut machines = two_hubs();
    // draugelis keeps no machine's sessions: only its live status says it is a hub.
    let mut draugelis = crate::lists::tests::machine("draugelis", "draugelis", Vec::new());
    draugelis.hub = Some(
        serde_json::from_value(serde_json::json!({
            "sessions": 0, "events": 0, "storage_bytes": 0, "hosts": [],
        }))
        .expect("a hub status"),
    );
    let connected = draugelis.clone();
    draugelis.hub = None;
    draugelis.connection = herder_client_core::ConnectionState::Disconnected {
        error: "timed out".to_owned(),
    };
    let dropped = draugelis.clone();
    draugelis.connection = herder_client_core::ConnectionState::Connecting;
    let retrying = draugelis;
    machines.push(connected.clone());
    window.show_machines(&machines);
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    until("the web artifacts row", || {
        has(&window.integrations_texts(), "On for 2 hubs")
    });
    for draugelis in [&dropped, &retrying, &dropped, &connected, &dropped] {
        *machines.last_mut().expect("draugelis") = draugelis.clone();
        window.show_machines(&machines);
        settle(Duration::from_millis(20));
        assert!(
            window.integrations_row("Web artifacts").is_some(),
            "the row stays"
        );
    }
    until("one hub on", || {
        has(&window.integrations_texts(), "On · artifacts.example.com")
    });
    window
        .integrations_row("Web artifacts")
        .expect("the web artifacts row")
        .emit_activate();
    settle(Duration::from_millis(50));
    let texts = window.integrations_texts();
    for wanted in ["home-hub", "draugelis", "Can’t reach"] {
        assert!(
            texts.iter().any(|text| text == wanted),
            "{wanted} in {texts:?}"
        );
    }
    window
        .integrations_row("draugelis")
        .expect("draugelis's row");
    window
        .integrations_row("home-hub")
        .expect("home-hub's row")
        .emit_activate();
    until("home-hub's settings", || {
        has(&window.integrations_texts(), "Quarterly plan")
    });
}

/// Every page Integrations and Hub open has a back button at the top, in its header bar.
#[gtk::test]
fn sub_pages_show_a_back_button() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    window.set_sender(web_artifacts_sender(
        Rc::clone(&sent),
        herder_protocol::WebArtifactSettings {
            enabled: false,
            listen: None,
            public_url: None,
            retention_days: None,
            storage: herder_protocol::WebArtifactStorage::Disk,
        },
        false,
    ));
    window.show_machines(&two_hubs());
    window.root().present();
    let shows_back = |page: Option<adw::NavigationPage>| {
        let page = page.expect("a page");
        let mut headers: Vec<adw::HeaderBar> = Vec::new();
        crate::window::find_all_for_test(page.upcast_ref(), &mut headers);
        let mut buttons: Vec<gtk::Button> = Vec::new();
        for header in &headers {
            crate::window::find_all_for_test(header.upcast_ref(), &mut buttons);
        }
        buttons
            .iter()
            .any(|b| b.icon_name().as_deref() == Some("go-previous-symbolic") && b.is_mapped())
    };
    window.pick_for_test(crate::lists::Section::Integrations);
    settle(Duration::from_millis(50));
    assert!(
        !shows_back(window.integrations_page_for_test()),
        "none on Integrations itself"
    );
    window.open_bot(
        &HostId::new("devbox"),
        &herder_protocol::BotId::new("trash-can"),
    );
    settle(Duration::from_millis(50));
    assert!(
        shows_back(window.integrations_page_for_test()),
        "a bot's page"
    );
    window.pick_for_test(crate::lists::Section::Hub);
    window.open_machine(&HostId::new("devbox"));
    settle(Duration::from_millis(50));
    assert!(shows_back(window.hub_page_for_test()), "a machine's page");
}

#[gtk::test]
fn web_artifacts_from_the_config_file_show_read_only_and_say_how_to_set_them_here() {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    window.set_sender(web_artifacts_sender(
        Rc::default(),
        herder_protocol::WebArtifactSettings {
            enabled: true,
            listen: Some("127.0.0.1:8080".to_owned()),
            public_url: Some("https://artifacts.example.com".to_owned()),
            retention_days: Some(365),
            storage: herder_protocol::WebArtifactStorage::Disk,
        },
        true,
    ));
    window.show_machines(&two_hubs());
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    until("the web artifacts row", || {
        has(&window.integrations_texts(), "On · artifacts.example.com")
    });
    window
        .integrations_row("Web artifacts")
        .expect("the web artifacts row")
        .emit_activate();
    until("the published artifact", || {
        has(&window.integrations_texts(), "Quarterly plan")
    });
    let page = window
        .integrations_page_for_test()
        .expect("the web artifacts page");
    let mut groups: Vec<adw::PreferencesGroup> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut groups);
    let links = groups
        .iter()
        .find(|group| group.title() == "Links")
        .expect("the links group");
    let said = links
        .description()
        .map(|d| d.to_string())
        .unwrap_or_default();
    assert!(
        said.starts_with("Managed by the hub’s config file")
            && said.contains("remove the [hub.web] section"),
        "{said}"
    );
    // The settings still show, with their values, but read-only; nothing applies them.
    let url = entry(&page, "Public URL");
    assert_eq!(url.text(), "https://artifacts.example.com");
    assert!(url.is_visible() && !url.is_sensitive());
    let listener = entry(&page, "Listener · ip:port");
    assert_eq!(listener.text(), "127.0.0.1:8080");
    assert!(!listener.is_sensitive());
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut buttons);
    assert!(
        buttons
            .iter()
            .any(|b| b.label().as_deref() == Some("Check"))
    );
    assert!(
        !buttons
            .iter()
            .any(|b| b.label().as_deref() == Some("Apply"))
    );
}

/// `two_hubs` with the jobs' project on devbox and the nightly job's running run's session
/// on it.
fn jobs_fleet() -> Vec<herder_client_core::Machine> {
    let mut machines = two_hubs();
    for machine in &mut machines {
        if machine.name == "devbox" {
            machine.projects = vec![
                serde_json::from_value(serde_json::json!({
                    "project_id": crate::jobs::fixtures::PROJECT, "name": "herder",
                    "paths": ["/home/me/herder"],
                }))
                .expect("a project"),
            ];
            machine.sessions = vec![crate::lists::tests::head(
                "s-r5",
                Some(crate::jobs::fixtures::PROJECT),
            )];
        }
    }
    machines
}

/// The window over `jobs_fleet` on Integrations, answering the hubs' job commands from the
/// fixtures with Scheduled jobs on, and the commands it sent.
pub(crate) fn jobs_window() -> (MainWindow, Sent) {
    jobs_window_with(true)
}

/// `jobs_window` with Scheduled jobs on or off at first; turning it on or off changes what the
/// hubs answer after.
pub(crate) fn jobs_window_with(enabled: bool) -> (MainWindow, Sent) {
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&sent);
    let integration = Rc::new(RefCell::new(crate::jobs::fixtures::integration(enabled)));
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        let answer = match &command {
            CommandBody::GetScheduledJobs => Some(CommandResult::ScheduledJobs {
                integration: integration.borrow().clone(),
            }),
            CommandBody::SetScheduledJobs { enabled } => {
                let set = crate::jobs::fixtures::integration(*enabled);
                *integration.borrow_mut() = set.clone();
                Some(CommandResult::ScheduledJobs { integration: set })
            }
            _ => crate::jobs::fixtures::answer(&command),
        };
        // The rest of Integrations: no bots, and hubs too old for web artifacts, not listed.
        let rest = match &command {
            CommandBody::ListBots => Some(Ok(CommandResult::Bots { bots: Vec::new() })),
            CommandBody::GetBotStatus => Some(Ok(CommandResult::BotStatus { bots: Vec::new() })),
            CommandBody::GetWebArtifacts => Some(Err(crate::app::NEWER_HERDER.to_owned())),
            // devbox is marked 24/7.
            CommandBody::GetHubWork => Some(Ok(CommandResult::HubWork {
                settings: herder_protocol::HubWorkSettings {
                    max_permission: PermissionMode::FullAccess,
                    always_on: host_id.as_str() == "devbox",
                },
            })),
            _ => None,
        };
        if let Some(rest) = rest {
            return Box::pin(async move { rest });
        }
        if answer.is_some() {
            log.borrow_mut().push((host_id, command));
        }
        Box::pin(async move { answer.ok_or_else(|| "unsupported".to_owned()) })
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    window.show_machines(&jobs_fleet());
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    (window, sent)
}

/// Activates the row of Integrations' open page that is named `name`, by the first text it
/// draws.
pub(crate) fn activate_jobs_row(window: &MainWindow, name: &str) {
    window
        .integrations_rows()
        .into_iter()
        .find(|row| {
            let mut texts = Vec::new();
            crate::window::collect_labels_for_test(row.upcast_ref(), &mut texts);
            row.title() == name || texts.first().is_some_and(|first| first == name)
        })
        .unwrap_or_else(|| panic!("the row {name}"))
        .emit_by_name::<()>("activated", &[]);
}

/// Presses the button labelled `label` on Integrations' open page.
pub(crate) fn press(window: &MainWindow, label: &str) {
    let page = window
        .integrations_page_for_test()
        .expect("Integrations' open page");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("a {label} button"))
        .emit_clicked();
}

/// Presses Set up on Integrations' Scheduled jobs row.
pub(crate) fn press_set_up(window: &MainWindow) {
    let row = window
        .integrations_row("Scheduled jobs")
        .expect("Scheduled jobs' row");
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
    buttons
        .iter()
        .find(|button| button.label().as_deref() == Some("Set up"))
        .expect("Set up on Scheduled jobs' row")
        .emit_clicked();
}

#[gtk::test]
fn scheduled_jobs_is_a_row_of_integrations_turned_on_and_off() {
    let (window, sent) = jobs_window_with(false);
    window.root().set_visible(true);
    until("the row", || {
        settle(Duration::from_millis(10));
        window.integrations_row("Scheduled jobs").is_some()
    });
    // Two hubs, one owned: the row offers Set up, and opens the list of hubs.
    until("how it stands", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Off")
    });
    press_set_up(&window);
    until("the hubs", || {
        settle(Duration::from_millis(10));
        window.integrations_row("office-hub").is_some()
    });
    activate_jobs_row(&window, "home-hub");
    until("the setup", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Turn on")
    });
    let texts = window.integrations_texts();
    assert!(has(&texts, "Off on home-hub"), "{texts:?}");
    assert!(!has(&texts, "New job…"), "{texts:?}");
    // Its runs go to machines marked 24/7, not to machines ticked here.
    assert!(
        texts.iter().any(|text| text.contains("marked 24/7")),
        "{texts:?}"
    );
    assert!(no_checkboxes(&window));
    press(&window, "Turn on");
    until("the jobs", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Nightly fixes")
    });
    assert!(
        sent.borrow()
            .iter()
            .any(|(hub, command)| hub.as_str() == "home-hub"
                && *command == CommandBody::SetScheduledJobs { enabled: true })
    );
    // On: the jobs, then Turn off.
    let texts = window.integrations_texts();
    assert!(has(&texts, "Turn off"), "{texts:?}");
    assert!(no_checkboxes(&window));
    press(&window, "Turn off");
    until("off again", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Turn on")
    });
    assert!(
        sent.borrow()
            .iter()
            .any(|(_, command)| *command == CommandBody::SetScheduledJobs { enabled: false })
    );
}

/// Goes back from Integrations' open page, and waits for its buttons to be freed, whose
/// handlers hold the page: the timer that asks the hub again ends once they are.
fn back_frees_the_page(window: &MainWindow) {
    let held: Vec<glib::WeakRef<gtk::Button>> = {
        let page = window
            .integrations_page_for_test()
            .expect("Integrations' open page");
        let mut buttons: Vec<gtk::Button> = Vec::new();
        crate::window::find_all_for_test(page.upcast_ref(), &mut buttons);
        buttons.iter().map(|button| button.downgrade()).collect()
    };
    // The header's Reload and at least one in the column.
    assert!(held.len() > 1, "the page's buttons: {}", held.len());
    window.integrations_back_for_test();
    until("the page's buttons to be freed", || {
        held.iter().all(|button| button.upgrade().is_none())
    });
}

#[gtk::test]
fn a_jobs_page_and_the_jobs_list_are_freed_on_going_back() {
    let (window, _) = jobs_window();
    window.open_jobs_for_test(&HostId::new("home-hub"));
    until("the 24/7 machines", || {
        has(&window.integrations_texts(), "Nightly fixes")
            && window.integrations_row("devbox").is_some()
    });
    activate_jobs_row(&window, "Nightly fixes");
    until("the job", || has(&window.integrations_texts(), "Run now"));
    back_frees_the_page(&window);
    // The list is still there, and still redraws.
    press(&window, "Turn off");
    until("the setup", || {
        has(&window.integrations_texts(), "Off on home-hub")
    });
    press(&window, "Turn on");
    until("the jobs again", || {
        has(&window.integrations_texts(), "Nightly fixes")
    });
    back_frees_the_page(&window);
}

#[gtk::test]
fn a_trackers_page_is_freed_on_going_back() {
    let (window, _, _) = trackers_window();
    window.open_tracker_for_test(&HostId::new("home-hub"), herder_protocol::Tracker::Basecamp);
    until("the page", || {
        has(&window.integrations_texts(), "Ada Admin")
    });
    back_frees_the_page(&window);
}

/// Whether Integrations' open page has no checkbox: Scheduled jobs ticks no machine.
fn no_checkboxes(window: &MainWindow) -> bool {
    window.integrations_rows().into_iter().all(|row| {
        let mut checks: Vec<gtk::CheckButton> = Vec::new();
        crate::window::find_all_for_test(row.upcast_ref(), &mut checks);
        checks.is_empty()
    })
}

#[gtk::test]
fn a_member_is_told_scheduled_jobs_is_off() {
    let (window, _) = jobs_window_with(false);
    window.open_jobs_for_test(&HostId::new("office-hub"));
    until("the page", || {
        settle(Duration::from_millis(10));
        has(
            &window.integrations_texts(),
            "Scheduled jobs is off on office-hub",
        )
    });
    let texts = window.integrations_texts();
    assert!(!has(&texts, "Turn on"), "{texts:?}");
    assert!(no_checkboxes(&window));
}

#[gtk::test]
fn a_hubs_page_has_no_jobs_row() {
    let (window, _) = jobs_window();
    window.pick_for_test(crate::lists::Section::Hub);
    window
        .hub_rows()
        .into_iter()
        .find(|row| row.title() == "home-hub")
        .expect("the hub's row")
        .emit_activate();
    settle(Duration::from_millis(100));
    let texts = window.hub_texts();
    assert!(
        !has(
            &texts,
            "Prompts the hub runs on a schedule, on your machines"
        ),
        "{texts:?}"
    );
}

#[gtk::test]
fn an_owner_sees_the_hubs_jobs_opens_one_and_runs_pauses_and_opens_its_runs() {
    let (window, sent) = jobs_window();
    let hub = HostId::new("home-hub");
    window.open_jobs_for_test(&hub);
    until("the jobs", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Nightly fixes")
    });
    let texts = window.integrations_texts();
    for wanted in [
        "3 jobs · 1 paused · on home-hub",
        "Every day at 03:00 · Europe/Vilnius · herder · Next",
        "Every Monday at 09:00 · Europe/Vilnius · herder · Paused",
        "Once, 16 Dec 2026, 10:00 · Europe/Vilnius",
        "Running",
        "New job…",
        "Turn off",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // The 24/7 machines it runs on, in place of machines to tick: devbox, not laptop, which
    // is asleep, nor studio, another hub's.
    until("the 24/7 machines", || {
        settle(Duration::from_millis(10));
        window.integrations_row("devbox").is_some()
    });
    let texts = window.integrations_texts();
    assert!(has(&texts, crate::always_on::TITLE), "{texts:?}");
    assert!(window.integrations_row("laptop").is_none(), "{texts:?}");
    assert!(no_checkboxes(&window));
    activate_jobs_row(&window, "Nightly fixes");
    until("the job's runs", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "cargo test failed")
    });
    let texts = window.integrations_texts();
    for wanted in [
        "Done · on work-mbp · took 42 min",
        "Failed · on devbox · took 5 min · cargo test failed in herder-daemon",
        "Missed: no machine took it in time",
        "Skipped: the previous run was still going",
        "Claude",
        "macOS",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    press(&window, "Pause");
    press(&window, "Run now");
    until("the changes", || {
        settle(Duration::from_millis(10));
        sent.borrow().len() >= 4
    });
    let id = herder_protocol::ScheduleId::new("j-nightly");
    let sent: Vec<CommandBody> = sent.borrow().iter().map(|(_, c)| c.clone()).collect();
    assert!(sent.contains(&CommandBody::PauseSchedule {
        schedule_id: id.clone(),
        paused: true
    }));
    assert!(sent.contains(&CommandBody::RunSchedule { schedule_id: id }));
    // The running run opens its session on devbox.
    activate_jobs_row(&window, "17 Dec 2026, 03:00");
    settle(Duration::from_millis(50));
    assert!(window.shows_session());
}

#[gtk::test]
fn a_member_sees_the_jobs_without_changing_them() {
    let (window, _) = jobs_window();
    window.open_jobs_for_test(&HostId::new("office-hub"));
    until("the jobs", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Nightly fixes")
    });
    let texts = window.integrations_texts();
    assert!(has(&texts, "Only the hub's owners create and change jobs"));
    assert!(!has(&texts, "New job…"), "{texts:?}");
    activate_jobs_row(&window, "Nightly fixes");
    until("the job's runs", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "cargo test failed")
    });
    let texts = window.integrations_texts();
    for absent in ["Run now", "Pause", "Edit…", "Delete…"] {
        assert!(!texts.iter().any(|t| t == absent), "{absent} in {texts:?}");
    }
}

/// Why no agent runs while the Personal agent is off, as the hub says.
const AGENT_OFF: &str = "the personal agent is off on this hub: an owner turns it on in the herder app, under Integrations";

/// The window over [`crate::screenshots::agent_fleet`], the hub answering
/// `get_personal_agent` with Juniper, and every command it sends.
fn agent_window(owner: bool) -> (MainWindow, Sent) {
    use herder_protocol::{PersonalAgent, Role};
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent: Sent = Rc::default();
    let log = Rc::clone(&sent);
    // Off until an owner turns it on, as on a new hub.
    let enabled = Rc::new(std::cell::Cell::new(false));
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        log.borrow_mut().push((host_id.clone(), command.clone()));
        if let CommandBody::SetPersonalAgentEnabled { enabled: on } = command {
            enabled.set(on);
        }
        let on = enabled.get();
        Box::pin(async move {
            Ok(match command {
                CommandBody::GetPersonalAgent
                | CommandBody::SetPersonalAgentName { .. }
                | CommandBody::SetPersonalAgentDefaults { .. }
                | CommandBody::SetPersonalAgentEnabled { .. } => CommandResult::PersonalAgent {
                    agent: PersonalAgent {
                        enabled: on,
                        name: "Juniper".into(),
                        named: true,
                        default_name: "Collie".into(),
                        prompt: "Merge once CI is green.".into(),
                        session: None,
                        waiting: (!on).then(|| AGENT_OFF.to_owned()),
                    },
                },
                // box is marked 24/7.
                CommandBody::GetHubWork => CommandResult::HubWork {
                    settings: herder_protocol::HubWorkSettings {
                        max_permission: PermissionMode::FullAccess,
                        always_on: host_id.as_str() == "h1",
                    },
                },
                _ => CommandResult::Applied,
            })
        })
    }));
    let (mut fleet, updates) = crate::screenshots::agent_fleet();
    if !owner {
        for machine in &mut fleet {
            machine.role = Some(Role::Member);
        }
    }
    window.show_machines(&fleet);
    for (key, update) in &updates {
        window.apply(key, update);
    }
    window.present();
    settle(Duration::from_millis(200));
    window.flush();
    (window, sent)
}

#[gtk::test]
fn the_personal_agent_is_pinned_by_name_and_its_helper_is_left_out() {
    let (window, sent) = agent_window(true);
    assert!(
        sent.borrow()
            .contains(&(HostId::new("hub"), CommandBody::GetPersonalAgent))
    );
    window.pick_for_test(crate::lists::Section::Chats);
    window.flush();
    let texts = window.list_texts();
    assert_eq!(
        texts.first().map(String::as_str),
        Some("Juniper"),
        "{texts:?}"
    );
    assert!(has(&texts, "Runs your work"), "{texts:?}");
    window.pick_for_test(crate::lists::Section::Board);
    window.flush();
    let texts = window.list_texts();
    assert_eq!(
        texts.first().map(String::as_str),
        Some("Juniper"),
        "{texts:?}"
    );
    assert!(has(&texts, "Dark theme for settings"), "{texts:?}");
    // The session's summary, under its title.
    assert!(has(&texts, "Adds a dark theme"), "{texts:?}");
    assert!(!has(&texts, "Fix the settings padding"), "{texts:?}");
}

#[gtk::test]
fn a_helper_is_a_card_in_its_agents_transcript_that_promotes_it() {
    let (window, sent) = agent_window(true);
    window.open(&SessionKey {
        host_id: HostId::new("h1"),
        session_id: SessionId::new("s-agent"),
    });
    settle(Duration::from_millis(200));
    let view = window.session_view();
    let texts = view.transcript_texts();
    assert!(has(&texts, "Fix the settings padding"), "{texts:?}");
    assert!(
        has(&texts, "Fixes the settings page's padding"),
        "{texts:?}"
    );
    sent.borrow_mut().clear();
    view.click_in_transcript("Promote");
    settle(Duration::from_millis(100));
    assert_eq!(
        *sent.borrow(),
        [(
            HostId::new("h1"),
            CommandBody::PromoteSession {
                session_id: SessionId::new("s-helper")
            }
        )]
    );
    view.click_in_transcript("Open");
    settle(Duration::from_millis(100));
    assert_eq!(
        window.session_view().key().map(|key| key.session_id),
        Some(SessionId::new("s-helper"))
    );
}

#[gtk::test]
fn the_hubs_page_names_the_agent() {
    let (window, sent) = agent_window(true);
    window.open_hub_for_test(&HostId::new("hub"));
    settle(Duration::from_millis(200));
    let texts = window.hub_page_texts();
    assert!(
        has(&texts, "Your agent's name (default: Collie)"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|text| text == "Juniper"), "{texts:?}");
    // What every agent shares is on the Personal agent integration's page.
    assert!(!has(&texts, "Agent prompt"), "{texts:?}");
    sent.borrow_mut().clear();
    let page = window.hub_page_for_test().expect("the hub's page");
    let mut entries: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut entries);
    let name = entries
        .iter()
        .find(|entry| entry.title().starts_with("Your agent's name"))
        .expect("the name");
    // An empty name goes back to the hub's default.
    name.set_text("  ");
    name.emit_by_name::<()>("apply", &[]);
    settle(Duration::from_millis(100));
    assert!(
        sent.borrow().contains(&(
            HostId::new("hub"),
            CommandBody::SetPersonalAgentName { name: None }
        )),
        "{:?}",
        sent.borrow()
    );
}

/// The Personal agent's page, opened from its row of Integrations.
fn open_agent_page(window: &MainWindow) {
    window.pick_for_test(crate::lists::Section::Integrations);
    window.open_personal_agent_for_test();
    until("the page", || {
        settle(Duration::from_millis(10));
        has(
            &window.integrations_texts(),
            crate::personal_agent::MACHINES_CAPTION,
        )
    });
}

/// The switch of the Personal agent's page.
fn agent_switch(window: &MainWindow) -> adw::SwitchRow {
    window
        .integrations_row("Personal agent")
        .expect("the switch")
        .downcast()
        .expect("a switch")
}

#[gtk::test]
fn the_personal_agent_is_an_integration_owners_turn_on_with_its_247_machines() {
    let (window, sent) = agent_window(true);
    window.pick_for_test(crate::lists::Section::Integrations);
    until("the row", || {
        settle(Duration::from_millis(10));
        window
            .integrations_row("Personal agent")
            .is_some_and(|row| {
                let mut texts = Vec::new();
                crate::window::collect_labels_for_test(row.upcast_ref(), &mut texts);
                has(&texts, "Off") && has(&texts, "Set up")
            })
    });
    open_agent_page(&window);
    until("the hub's answer", || {
        settle(Duration::from_millis(10));
        window.integrations_row("box").is_some() && has(&window.integrations_texts(), AGENT_OFF)
    });
    let texts = window.integrations_texts();
    for wanted in [
        "Waiting",
        AGENT_OFF,
        "Agent prompt",
        crate::always_on::TITLE,
        crate::personal_agent::MACHINES_CAPTION,
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    let switch = agent_switch(&window);
    assert!(!switch.is_active() && switch.is_sensitive());

    sent.borrow_mut().clear();
    switch.set_active(true);
    until("on", || {
        settle(Duration::from_millis(10));
        !has(&window.integrations_texts(), AGENT_OFF)
    });
    assert!(sent.borrow().contains(&(
        HostId::new("hub"),
        CommandBody::SetPersonalAgentEnabled { enabled: true }
    )));
    assert!(agent_switch(&window).is_active());

    // The defaults are saved together.
    press(&window, "Save");
    until("the defaults", || {
        sent.borrow().iter().any(|(_, command)| {
            matches!(command, CommandBody::SetPersonalAgentDefaults { default_name, prompt }
                if default_name == "Collie" && prompt == "Merge once CI is green.")
        })
    });

    // A 24/7 machine opens its page.
    activate_jobs_row(&window, "box");
    settle(Duration::from_millis(50));
    assert_eq!(window.section_for_test(), crate::lists::Section::Hub);
}

#[gtk::test]
fn a_member_sees_the_personal_agent_without_changing_it() {
    let (window, sent) = agent_window(false);
    open_agent_page(&window);
    settle(Duration::from_millis(100));
    let page = window
        .integrations_page_for_test()
        .expect("the agent's page");
    let mut groups: Vec<adw::PreferencesGroup> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut groups);
    let defaults = groups
        .iter()
        .find(|group| group.title() == "Every agent on this hub")
        .expect("the defaults");
    assert!(!defaults.is_visible());
    assert!(!agent_switch(&window).is_sensitive());
    // A machine tells only its owners whether it is marked 24/7.
    assert!(has(
        &window.integrations_texts(),
        crate::always_on::MEMBERS_ONLY
    ));
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|(_, command)| *command == CommandBody::GetHubWork)
    );
}

/// The addresses the app opened in the browser.
pub(crate) type Opened = Rc<RefCell<Vec<String>>>;

/// The window over `jobs_fleet` on Integrations, answering the hubs' tracker commands from the
/// fake trackers (`trackers::fixtures`), with both on at first: Basecamp connected, Jira with
/// a failed check and no project connection. Returns the commands it sent and the addresses it
/// opened.
pub(crate) fn trackers_window() -> (MainWindow, Sent, Opened) {
    use herder_protocol::{ConnectionMethod, ConnectionScope, Tracker, TrackerAuth};
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent: Sent = Rc::new(RefCell::new(Vec::new()));
    let opened: Opened = Rc::default();
    let log = Rc::clone(&sent);
    let trackers = Rc::new(RefCell::new(
        crate::trackers::TRACKERS.map(|t| crate::trackers::fixtures::integration(t, true)),
    ));
    let settings = Rc::new(RefCell::new(crate::trackers::fixtures::settings(
        &herder_protocol::ProjectId::new(crate::jobs::fixtures::PROJECT),
    )));
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        let index = |tracker: Tracker| usize::from(tracker == Tracker::Jira);
        let integration = |tracker: Tracker| CommandResult::TrackerIntegration {
            integration: trackers.borrow()[index(tracker)].clone(),
        };
        let answer: Result<CommandResult, String> = match &command {
            CommandBody::GetTrackerIntegration { tracker } => Ok(integration(*tracker)),
            CommandBody::SetTrackerIntegration { tracker, enabled } => {
                trackers.borrow_mut()[index(*tracker)].enabled = *enabled;
                Ok(integration(*tracker))
            }
            CommandBody::ConnectTracker {
                tracker,
                auth: TrackerAuth::Oauth,
                ..
            } => Ok(CommandResult::TrackerAuthorize {
                url: format!(
                    "https://{}.example.com/authorize?state=s1",
                    tracker.as_str()
                ),
            }),
            CommandBody::ConnectTracker {
                tracker,
                scope: ConnectionScope::Project,
                auth: TrackerAuth::ApiToken { site, .. },
            } => {
                trackers.borrow_mut()[index(*tracker)].project_connection =
                    Some(crate::trackers::fixtures::connection(
                        "herder",
                        site,
                        ConnectionMethod::ApiToken,
                    ));
                Ok(integration(*tracker))
            }
            CommandBody::DisconnectTracker { tracker, scope } => {
                let mut all = trackers.borrow_mut();
                let one = &mut all[index(*tracker)];
                match scope {
                    ConnectionScope::Yours => one.your_connection = None,
                    ConnectionScope::Project => one.project_connection = None,
                }
                drop(all);
                Ok(integration(*tracker))
            }
            CommandBody::ListTrackerProjects { tracker } => Ok(CommandResult::TrackerProjects {
                projects: crate::trackers::fixtures::projects(*tracker),
            }),
            CommandBody::GetTaskSettings { .. } => Ok(CommandResult::TaskSettings {
                settings: settings.borrow().clone(),
            }),
            CommandBody::SetTaskSettings { settings: set } => {
                *settings.borrow_mut() = set.clone();
                Ok(CommandResult::TaskSettings {
                    settings: set.clone(),
                })
            }
            CommandBody::ListSecrets => Ok(CommandResult::Secrets {
                sets: Vec::new(),
                secrets: Vec::new(),
            }),
            CommandBody::CreateSecretSet { .. } | CommandBody::PutSecret { .. } => {
                Ok(CommandResult::Applied)
            }
            CommandBody::GetWebArtifacts => Ok(CommandResult::WebArtifacts {
                web_artifacts: Box::new(herder_protocol::WebArtifacts {
                    settings: herder_protocol::WebArtifactSettings {
                        enabled: true,
                        public_url: Some("https://hub.example.com".to_owned()),
                        ..Default::default()
                    },
                    deployment: false,
                    storage_keys: true,
                }),
            }),
            CommandBody::ListBots => Ok(CommandResult::Bots { bots: Vec::new() }),
            CommandBody::GetBotStatus => Ok(CommandResult::BotStatus { bots: Vec::new() }),
            _ => crate::jobs::fixtures::answer(&command).ok_or_else(|| "unsupported".to_owned()),
        };
        if !matches!(
            command,
            CommandBody::GetTrackerIntegration { .. }
                | CommandBody::ListBots
                | CommandBody::GetBotStatus
                | CommandBody::GetWebArtifacts
                | CommandBody::GetScheduledJobs
        ) {
            log.borrow_mut().push((host_id, command));
        }
        Box::pin(async move { answer })
    }));
    let urls = Rc::clone(&opened);
    window.set_open_url_for_test(Rc::new(move |url: &str| {
        urls.borrow_mut().push(url.to_owned());
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    window.show_machines(&jobs_fleet());
    window.pick_for_test(crate::lists::Section::Integrations);
    window.root().present();
    (window, sent, opened)
}

/// The commands `sent` holds, without their hosts.
fn commands(sent: &Sent) -> Vec<CommandBody> {
    sent.borrow().iter().map(|(_, c)| c.clone()).collect()
}

#[gtk::test]
fn basecamp_and_jira_are_rows_of_integrations_each_opening_its_hubs() {
    let (window, _, _) = trackers_window();
    until("the rows", || {
        settle(Duration::from_millis(10));
        window.integrations_row("Basecamp").is_some() && window.integrations_row("Jira").is_some()
    });
    until("how they stand", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "On for 2 hubs")
    });
    // Jira is no longer coming soon.
    let texts = window.integrations_texts();
    let soon = texts
        .iter()
        .skip_while(|t| *t != "Coming soon")
        .nth(1)
        .cloned()
        .unwrap_or_default();
    assert!(!soon.contains("Jira"), "{soon}");
    window
        .integrations_row("Basecamp")
        .expect("Basecamp's row")
        .emit_by_name::<()>("activated", &[]);
    until("the hubs", || {
        settle(Duration::from_millis(10));
        window.integrations_row("office-hub").is_some()
    });
    activate_jobs_row(&window, "home-hub");
    until("the page", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Ada Admin")
    });
    let texts = window.integrations_texts();
    for wanted in [
        "On · on home-hub",
        "Your connection",
        "Project connection",
        "herder",
        "Acme · OAuth · since",
        "Disconnect",
        "OAuth app",
        "https://hub.example.com/trackers/callback",
        "Turn off",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
}

#[gtk::test]
fn an_owner_turns_a_tracker_off_and_on_and_disconnects() {
    use herder_protocol::{ConnectionScope, Tracker};
    let (window, sent, _) = trackers_window();
    window.open_tracker_for_test(&HostId::new("home-hub"), Tracker::Basecamp);
    until("the page", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Ada Admin")
    });
    press(&window, "Turn off");
    until("the setup", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Off on home-hub")
    });
    press(&window, "Turn on");
    until("the page again", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Your connection")
    });
    // Your connection's Disconnect comes first.
    press(&window, "Disconnect");
    until("the connection gone", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Not connected")
    });
    let sent = commands(&sent);
    assert!(sent.contains(&CommandBody::SetTrackerIntegration {
        tracker: Tracker::Basecamp,
        enabled: false
    }));
    assert!(sent.contains(&CommandBody::SetTrackerIntegration {
        tracker: Tracker::Basecamp,
        enabled: true
    }));
    assert!(sent.contains(&CommandBody::DisconnectTracker {
        tracker: Tracker::Basecamp,
        scope: ConnectionScope::Yours
    }));
}

#[gtk::test]
fn a_member_sees_a_tracker_but_connects_only_their_own_account() {
    use herder_protocol::Tracker;
    let (window, _, _) = trackers_window();
    window.open_tracker_for_test(&HostId::new("office-hub"), Tracker::Jira);
    until("the page", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Project connection")
    });
    let texts = window.integrations_texts();
    assert!(has(&texts, "Only the hub’s owners connect it"), "{texts:?}");
    for hidden in ["Turn off", "Use an API token…", "OAuth app"] {
        assert!(!has(&texts, hidden), "{hidden} in {texts:?}");
    }
    assert!(has(&texts, "Connect…"), "{texts:?}");
}

#[gtk::test]
fn jira_shows_its_last_error_and_connects_with_oauth_in_the_browser() {
    use herder_protocol::{ConnectionScope, Tracker, TrackerAuth};
    let (window, sent, opened) = trackers_window();
    window.open_tracker_for_test(&HostId::new("home-hub"), Tracker::Jira);
    until("the page", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Project connection")
    });
    let texts = window.integrations_texts();
    for wanted in [
        "On · No project connection · on home-hub",
        "The hub’s last check of Jira failed",
        "Jira answered 503 Service Unavailable",
        "read:jira-work",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // Your connection's Connect comes first.
    press(&window, "Connect…");
    until("the browser", || {
        settle(Duration::from_millis(10));
        !opened.borrow().is_empty()
    });
    assert_eq!(
        opened.borrow().as_slice(),
        ["https://jira.example.com/authorize?state=s1"]
    );
    until("the note", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Finish in your browser")
    });
    assert!(commands(&sent).contains(&CommandBody::ConnectTracker {
        tracker: Tracker::Jira,
        scope: ConnectionScope::Yours,
        auth: TrackerAuth::Oauth,
    }));
}

#[gtk::test]
fn a_jira_api_token_goes_to_the_hub_as_a_secret_then_is_named() {
    use herder_protocol::{ConnectionScope, SecretRef, Tracker, TrackerAuth};
    let (window, sent, _) = trackers_window();
    window.open_tracker_for_test(&HostId::new("home-hub"), Tracker::Jira);
    until("the page", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "Use an API token…")
    });
    press(&window, "Use an API token…");
    settle(Duration::from_millis(100));
    let dialog = window.dialog();
    let mut entries: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(dialog.upcast_ref(), &mut entries);
    for (title, text) in [
        ("Site, such as example.atlassian.net", "acme.atlassian.net"),
        ("The herder account’s email", "herder@acme.example"),
        ("API token", "ATATT-secret"),
    ] {
        entries
            .iter()
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("the {title} row"))
            .set_text(text);
    }
    dialog.emit_by_name_with_details::<()>(
        "response",
        glib::Quark::from_str("connect"),
        &[&"connect"],
    );
    until("the connection", || {
        settle(Duration::from_millis(10));
        has(
            &window.integrations_texts(),
            "acme.atlassian.net · API token",
        )
    });
    let sent = commands(&sent);
    let put = sent
        .iter()
        .position(|c| {
            matches!(c, CommandBody::PutSecret { set, name, value, .. }
                if set == "trackers" && name == "JIRA_API_TOKEN" && value.expose() == "ATATT-secret")
        })
        .expect("the token put on the hub");
    let connect = sent
        .iter()
        .position(|c| {
            c == &CommandBody::ConnectTracker {
                tracker: Tracker::Jira,
                scope: ConnectionScope::Project,
                auth: TrackerAuth::ApiToken {
                    site: "acme.atlassian.net".to_owned(),
                    email: "herder@acme.example".to_owned(),
                    secret: SecretRef {
                        set: Some("trackers".to_owned()),
                        name: "JIRA_API_TOKEN".to_owned(),
                    },
                },
            }
        })
        .expect("the token named");
    assert!(put < connect);
    // The token itself never travels in a tracker command.
    assert!(!format!("{sent:?}").contains("ATATT-secret\" }"));
}

#[gtk::test]
fn the_oauth_apps_id_and_secret_go_to_the_trackers_set() {
    use herder_protocol::Tracker;
    let (window, sent, _) = trackers_window();
    window.open_tracker_for_test(&HostId::new("home-hub"), Tracker::Basecamp);
    until("the guide", || {
        settle(Duration::from_millis(10));
        has(&window.integrations_texts(), "launchpad.37signals.com")
    });
    let page = window.integrations_page_for_test().expect("the page");
    let mut entries: Vec<adw::EntryRow> = Vec::new();
    crate::window::find_all_for_test(page.upcast_ref(), &mut entries);
    for (title, text) in [("Client id", "abc123"), ("Client secret", "s3cret")] {
        entries
            .iter()
            .find(|row| row.title() == title)
            .unwrap_or_else(|| panic!("the {title} row"))
            .set_text(text);
    }
    press(&window, "Save");
    until("both saved", || {
        settle(Duration::from_millis(10));
        commands(&sent)
            .iter()
            .filter(|c| matches!(c, CommandBody::PutSecret { .. }))
            .count()
            == 2
    });
    let sent = commands(&sent);
    assert!(sent.contains(&CommandBody::CreateSecretSet {
        set: "trackers".to_owned(),
        assertion: None
    }));
    for (wanted, value) in [
        ("BASECAMP_CLIENT_ID", "abc123"),
        ("BASECAMP_CLIENT_SECRET", "s3cret"),
    ] {
        assert!(
            sent.iter().any(
                |c| matches!(c, CommandBody::PutSecret { set, name, value: v, .. }
                if set == "trackers" && name == wanted && v.expose() == value)
            ),
            "{wanted}"
        );
    }
}

/// The project `herder`'s settings, then its tasks on `home-hub`, as their rows open them.
fn open_project_tasks(window: &MainWindow) {
    window.pick_for_test(crate::lists::Section::Project(
        herder_protocol::ProjectId::new(crate::jobs::fixtures::PROJECT),
    ));
    let settings = window.open_project_settings_for_test();
    let row = settings
        .rows()
        .into_iter()
        .filter_map(|row| row.downcast::<adw::ActionRow>().ok())
        .find(|row| {
            row.title() == "Sources, prompt and how they run"
                && row.subtitle().as_deref() == Some("On home-hub")
        })
        .expect("the tasks row on home-hub");
    row.emit_by_name::<()>("activated", &[]);
}

#[gtk::test]
fn a_projects_tasks_show_its_sources_and_send_each_change() {
    let (window, sent, _) = trackers_window();
    open_project_tasks(&window);
    until("the sources", || {
        settle(Duration::from_millis(10));
        has(&window.window_texts(), "Basecamp · Website")
    });
    let texts = window.window_texts();
    for wanted in [
        "Tasks · herder",
        "To-dos assigned to herder in Bugs",
        "Jira · Web platform",
        "labels = agent",
        "At once",
        "Permission",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
    // The prompt starts as the hub's default.
    let mut views: Vec<gtk::TextView> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut views);
    assert!(views.iter().any(|view| {
        let buffer = view.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false)
            == herder_protocol::DEFAULT_TASK_TEMPLATE
    }));
    let mut spins: Vec<adw::SpinRow> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut spins);
    spins.last().expect("At once").set_value(4.0);
    until("the change", || {
        settle(Duration::from_millis(10));
        commands(&sent).iter().any(
            |c| matches!(c, CommandBody::SetTaskSettings { settings } if settings.at_once == 4),
        )
    });
}

#[gtk::test]
fn a_source_is_picked_from_the_trackers_projects() {
    let (window, sent, _) = trackers_window();
    open_project_tasks(&window);
    until("the sources", || {
        settle(Duration::from_millis(10));
        has(&window.window_texts(), "Add source…")
    });
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(window.root().upcast_ref(), &mut buttons);
    buttons
        .iter()
        .rfind(|b| b.label().as_deref() == Some("Add source…"))
        .expect("Add source")
        .emit_clicked();
    settle(Duration::from_millis(100));
    // Website is taken already: only Mobile app is offered.
    let dialog = window.dialog();
    until("the projects", || {
        settle(Duration::from_millis(10));
        let mut combos: Vec<adw::ComboRow> = Vec::new();
        crate::window::find_all_for_test(dialog.upcast_ref(), &mut combos);
        combos
            .iter()
            .find(|row| row.title() == "Project")
            .and_then(|row| row.model())
            .is_some_and(|model| model.n_items() == 1)
    });
    dialog.emit_by_name_with_details::<()>("response", glib::Quark::from_str("add"), &[&"add"]);
    until("the source sent", || {
        settle(Duration::from_millis(10));
        commands(&sent).iter().any(|c| {
            matches!(c, CommandBody::SetTaskSettings { settings }
            if settings.sources.len() == 3
                && settings.sources[2].tracker_project == "2085958500"
                && settings.sources[2].filter.is_none())
        })
    });
    assert!(commands(&sent).contains(&CommandBody::ListTrackerProjects {
        tracker: herder_protocol::Tracker::Basecamp
    }));
}

/// The window over `jobs_fleet`, home-hub listing a task in every state (`tasks::fixtures`)
/// and office-hub none. Start queues a task, but is refused on the failed one. Returns the
/// commands it sent and the addresses it opened.
pub(crate) fn tasks_window() -> (MainWindow, Sent, Opened) {
    use herder_protocol::{ErrorCode, TaskState};
    adw::init().expect("libadwaita initializes");
    let window = MainWindow::new(None);
    let sent: Sent = Rc::new(RefCell::new(Vec::new()));
    let opened: Opened = Rc::default();
    let log = Rc::clone(&sent);
    let listed = Rc::new(RefCell::new(crate::tasks::fixtures::tasks(
        crate::jobs::fixtures::PROJECT,
    )));
    window.set_sender(Rc::new(move |host_id: HostId, command| {
        let answer: Result<CommandResult, String> = match &command {
            CommandBody::ListTasks if host_id.as_str() == "home-hub" => Ok(CommandResult::Tasks {
                tasks: listed.borrow().clone(),
            }),
            CommandBody::ListTasks => Ok(CommandResult::Tasks { tasks: Vec::new() }),
            CommandBody::StartTask { task_id, .. } if task_id == "7004" => {
                let refused = herder_protocol::ErrorInfo {
                    code: ErrorCode::Conflict,
                    message: "Basecamp task 7004 is already running".to_owned(),
                };
                Err(crate::app::describe(herder_client_core::Error::Rejected {
                    info: refused,
                }))
            }
            CommandBody::StartTask {
                task_id,
                project_id,
                ..
            } => {
                let mut all = listed.borrow_mut();
                let task = all
                    .iter_mut()
                    .find(|t| &t.task.task_id == task_id)
                    .expect("a listed task");
                task.state = TaskState::Queued;
                task.project_id = task.project_id.clone().or_else(|| project_id.clone());
                Ok(CommandResult::Task { task: task.clone() })
            }
            _ => crate::jobs::fixtures::answer(&command).ok_or_else(|| "unsupported".to_owned()),
        };
        if matches!(command, CommandBody::StartTask { .. }) {
            log.borrow_mut().push((host_id, command));
        }
        Box::pin(async move { answer })
    }));
    let urls = Rc::clone(&opened);
    window.set_open_url_for_test(Rc::new(move |url: &str| {
        urls.borrow_mut().push(url.to_owned());
    }));
    window.set_ops(Rc::new(FakeOps(Rc::default(), Rc::default())));
    window.show_machines(&jobs_fleet());
    window.pick_for_test(crate::lists::Section::Tasks);
    window.root().present();
    (window, sent, opened)
}

/// The button on Tasks labelled `label` in the row of the task titled `title`.
fn task_button(window: &MainWindow, title: &str, label: &str) -> gtk::Widget {
    find_task_button(window, title, label).unwrap_or_else(|| panic!("a {label} button on {title}"))
}

fn find_task_button(window: &MainWindow, title: &str, label: &str) -> Option<gtk::Widget> {
    let mut rows: Vec<adw::ActionRow> = Vec::new();
    crate::window::find_all_for_test(&window.tasks_page_for_test(), &mut rows);
    let row = rows
        .into_iter()
        .find(|row| {
            let mut texts = Vec::new();
            crate::window::collect_labels_for_test(row.upcast_ref(), &mut texts);
            texts.first().is_some_and(|first| first == title)
        })
        .unwrap_or_else(|| panic!("the row of {title}"));
    let mut buttons: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(row.upcast_ref(), &mut buttons);
    let mut menus: Vec<gtk::MenuButton> = Vec::new();
    crate::window::find_all_for_test(row.upcast_ref(), &mut menus);
    menus
        .into_iter()
        .find(|menu| menu.label().as_deref() == Some(label))
        .map(|menu| menu.upcast())
        .or_else(|| {
            buttons
                .into_iter()
                .find(|button| button.label().as_deref() == Some(label))
                .map(|button| button.upcast())
        })
}

pub(crate) fn press_task(window: &MainWindow, title: &str, label: &str) {
    task_button(window, title, label)
        .downcast::<gtk::Button>()
        .expect("a button")
        .emit_clicked();
}

#[gtk::test]
fn tasks_lists_both_sections_by_project_with_every_state() {
    let (window, _, _) = tasks_window();
    until("the tasks", || {
        settle(Duration::from_millis(10));
        has(&window.tasks_texts(), "Fix the login redirect")
    });
    let texts = window.tasks_texts();
    let at = |wanted: &str| {
        texts
            .iter()
            .position(|t| t == wanted)
            .unwrap_or_else(|| panic!("{wanted} in {texts:?}"))
    };
    // Assigned to me first, its herder project before the unlinked tracker project.
    assert!(at("Assigned to me") < at("herder"));
    assert!(at("herder") < at("Fix the login redirect"));
    assert!(at("Fix the login redirect") < at("Jira · WEB"));
    assert!(at("Jira · WEB") < at("Cache the avatars"));
    assert!(at("Cache the avatars") < at("For the agent"));
    assert!(at("For the agent") < at("Add a dark mode toggle"));
    for wanted in [
        "2 assigned to you · 6 for the agent",
        "Feeds no herder project",
        "New · WEB · on home-hub",
        "Running · Website · on home-hub",
        "Queued · Website · on home-hub",
        "PR open · Website · on home-hub",
        "Failed · Website · on home-hub · the run ended without a pull request",
        "Closed in tracker · Website · on home-hub",
    ] {
        assert!(has(&texts, wanted), "{wanted} in {texts:?}");
    }
}

#[gtk::test]
fn a_task_links_to_its_session_pull_request_and_page_and_starts_when_not_running() {
    let (window, _, opened) = tasks_window();
    until("the tasks", || {
        settle(Duration::from_millis(10));
        has(&window.tasks_texts(), "Add a dark mode toggle")
    });
    // Start sits on every task but the queued and running ones.
    for title in [
        "Fix the login redirect",
        "Update the pricing table",
        "Retire the old API keys",
    ] {
        task_button(&window, title, "Start");
    }
    for title in ["Add a dark mode toggle", "Translate the settings page"] {
        assert!(
            find_task_button(&window, title, "Start").is_none(),
            "{title} has no Start"
        );
    }
    press_task(&window, "Update the pricing table", "Pull request");
    assert_eq!(
        opened.borrow().last().map(String::as_str),
        Some("https://github.com/herder-sh/herder/pull/1400")
    );
    let mut rows: Vec<adw::ActionRow> = Vec::new();
    crate::window::find_all_for_test(&window.tasks_page_for_test(), &mut rows);
    rows.iter()
        .find(|row| {
            let mut texts = Vec::new();
            crate::window::collect_labels_for_test(row.upcast_ref(), &mut texts);
            texts.first().is_some_and(|t| t == "Index the search page")
        })
        .expect("the row")
        .emit_by_name::<()>("activated", &[]);
    assert_eq!(
        opened.borrow().last().map(String::as_str),
        Some("https://acme.atlassian.net/browse/WEB-40")
    );
    press_task(&window, "Add a dark mode toggle", "Session");
    until("the session", || {
        settle(Duration::from_millis(10));
        window.shows_session()
    });
    assert_eq!(window.section_for_test(), crate::lists::Section::Board);
}

#[gtk::test]
fn start_runs_a_task_and_asks_for_the_project_of_an_unlinked_one() {
    let (window, sent, _) = tasks_window();
    until("the tasks", || {
        settle(Duration::from_millis(10));
        has(&window.tasks_texts(), "Cache the avatars")
    });
    press_task(&window, "Fix the login redirect", "Start");
    until("it queued", || {
        settle(Duration::from_millis(10));
        has(&window.tasks_texts(), "Queued · WEB · on home-hub")
    });
    // An unlinked task's Start is a menu of the herder projects.
    let menu = task_button(&window, "Cache the avatars", "Start")
        .downcast::<gtk::MenuButton>()
        .expect("a menu");
    let popover = menu.popover().expect("its projects");
    let mut entries: Vec<gtk::Button> = Vec::new();
    crate::window::find_all_for_test(popover.upcast_ref(), &mut entries);
    entries
        .iter()
        .find(|b| b.label().as_deref() == Some("herder"))
        .expect("the herder project")
        .emit_clicked();
    until("both started", || {
        settle(Duration::from_millis(10));
        sent.borrow().len() == 2
    });
    let project = herder_protocol::ProjectId::new(crate::jobs::fixtures::PROJECT);
    assert_eq!(
        commands(&sent),
        vec![
            CommandBody::StartTask {
                tracker: herder_protocol::Tracker::Jira,
                task_id: "WEB-12".to_owned(),
                project_id: None,
            },
            CommandBody::StartTask {
                tracker: herder_protocol::Tracker::Jira,
                task_id: "WEB-31".to_owned(),
                project_id: Some(project),
            },
        ]
    );
    // A refusal says why, in plain words.
    press_task(&window, "Retire the old API keys", "Start");
    until("the refusal", || {
        settle(Duration::from_millis(10));
        has(
            &window.tasks_texts(),
            "Couldn’t start “Retire the old API keys”. Basecamp task 7004 is already running.",
        )
    });
}

#[gtk::test]
fn a_project_counts_its_open_agent_tasks_and_opens_them() {
    let (window, _, _) = tasks_window();
    let project = herder_protocol::ProjectId::new(crate::jobs::fixtures::PROJECT);
    until("the tasks", || {
        settle(Duration::from_millis(10));
        has(&window.tasks_texts(), "Fix the login redirect")
    });
    window.pick_for_test(crate::lists::Section::Project(project.clone()));
    let count = window.project_tasks_for_test().expect("the count");
    assert_eq!(count.label().as_deref(), Some("3 agent tasks"));
    count.emit_clicked();
    assert_eq!(window.section_for_test(), crate::lists::Section::Tasks);
    let texts = window.tasks_texts();
    assert!(has(&texts, "Only herder’s tasks"), "{texts:?}");
    assert!(!has(&texts, "Cache the avatars"), "{texts:?}");
    assert!(has(&texts, "Fix the login redirect"), "{texts:?}");
    // Tasks from the sidebar shows them all again.
    window.pick_for_test(crate::lists::Section::Tasks);
    assert!(has(&window.tasks_texts(), "Cache the avatars"));
    // Other projects, and other sections, show no count.
    window.pick_for_test(crate::lists::Section::Board);
    assert!(window.project_tasks_for_test().is_none());
}
