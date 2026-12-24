//! The web app in a headless browser, against a real daemon with the fake adapter: a person
//! pastes the daemon's address and fingerprint on the welcome page, signs in with their
//! passkey, and sees the machine and its session in the window; opened again, the app shows
//! them without signing in. Then they start a session, send it a message, answer its approval
//! and its question, and watch its reply stream in. On the machine's page they add a public
//! address; under Providers they add an account through the provider's own login, which runs
//! on the machine, and remove it again from its page. An owner opens a terminal in the session,
//! types in it, resizes it and detaches from it; a member sees none, and is refused one.
//! With the daemon's hub added too, they add a Slack bot, whose tokens the app keeps on the
//! hub, then open a person's switches and add a fact to the bot's memory; they write a skill
//! and edit it; and they rename a project and give it a setup command on its settings page. On
//! the hub, its owner adds a provider login through the hub's proxy, and turns Scheduled jobs
//! on and adds a job. And they tour a session
//! with every part: its pull request, artifact, child and its report, sub-agent, checkpoints,
//! find, inspector, a message they queue and take back, and the secret its agent requests,
//! which they store on the hub. A person adds a project from the machine's folders, starts a
//! session in it with a skill, finds it under the project, and sorts the Board by project.
//! With no machine, a person explores the demo and leaves it.
//! The owner invites a member, who joins from another browser profile with a new passkey, and
//! approves a terminal's login code.
//!
//! The daemon is herder-client-core's `examples/browser_daemon.rs`, which a browser cannot
//! start: run it first and build this test with the `HERDER_BROWSER_*` lines it writes in the
//! environment, as `ci` does. Built without them, the test passes without connecting anywhere.
//! The passkey is the daemon's recorded test passkey, signed here as a platform authenticator on
//! `herder.sh` would, since WebAuthn for `herder.sh` works only on a `herder.sh` page.

#![cfg(target_arch = "wasm32")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use herder_client_core::{Client, Error, FleetMachine};
use herder_protocol::{
    AssertionResponse, CommandBody, CommandResult, ErrorCode, HostId, PASSKEY_RP_ID,
    PasskeyAssertion, PasskeyChallenge, PasskeyCreation, PasskeyRegistration, RegistrationResponse,
    SessionId, TerminalId,
};
use herder_web::{App, Passkeys};
use leptos::prelude::*;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use wasm_bindgen::JsCast;
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};
use web_sys::{Element, HtmlElement, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement};

wasm_bindgen_test_configure!(run_in_browser);

const TIMEOUT: Duration = Duration::from_secs(30);

/// What `browser_daemon` printed.
struct Daemon {
    tunnel: &'static str,
    fingerprint: &'static str,
    passkey: &'static str,
    member_passkey: &'static str,
    hub_tunnel: &'static str,
    hub_fingerprint: &'static str,
    session: &'static str,
    tour: &'static str,
    folders: &'static str,
}

fn daemon() -> Option<Daemon> {
    Some(Daemon {
        tunnel: option_env!("HERDER_BROWSER_TUNNEL")?,
        fingerprint: option_env!("HERDER_BROWSER_FINGERPRINT")?,
        passkey: option_env!("HERDER_BROWSER_PASSKEY")?,
        member_passkey: option_env!("HERDER_BROWSER_MEMBER_PASSKEY")?,
        hub_tunnel: option_env!("HERDER_BROWSER_HUB_TUNNEL")?,
        hub_fingerprint: option_env!("HERDER_BROWSER_HUB_FINGERPRINT")?,
        session: option_env!("HERDER_BROWSER_SESSION")?,
        tour: option_env!("HERDER_BROWSER_TOUR")?,
        folders: option_env!("HERDER_BROWSER_FOLDERS")?,
    })
}

/// Signs `challenge` with the passkey `exported` (`<credential id>.<PKCS#8 key>.<user
/// handle>`, each base64url), as a platform authenticator on `herder.sh` would.
fn assert(exported: &str, challenge: &PasskeyChallenge) -> PasskeyAssertion {
    let parts: Vec<Vec<u8>> = exported
        .split('.')
        .map(|part| URL_SAFE_NO_PAD.decode(part).unwrap())
        .collect();
    let [credential_id, pkcs8, user_handle] = &parts[..] else {
        panic!("not an exported passkey: {exported}");
    };
    let rng = SystemRandom::new();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8, &rng).unwrap();
    let client_data = serde_json::to_vec(&serde_json::json!({
        "type": "webauthn.get",
        "challenge": challenge.challenge,
        "origin": "https://herder.sh",
        "crossOrigin": false,
    }))
    .unwrap();
    // The RP id hash; user present and verified, backup eligible and backed up; counter 0.
    let mut auth_data = digest(&SHA256, PASSKEY_RP_ID.as_bytes()).as_ref().to_vec();
    auth_data.push(0x01 | 0x04 | 0x08 | 0x10);
    auth_data.extend([0; 4]);
    let mut signed = auth_data.clone();
    signed.extend(digest(&SHA256, &client_data).as_ref());
    let signature = key.sign(&rng, &signed).unwrap();
    let id = URL_SAFE_NO_PAD.encode(credential_id);
    PasskeyAssertion {
        id: id.clone(),
        raw_id: id,
        response: AssertionResponse {
            client_data_json: URL_SAFE_NO_PAD.encode(client_data),
            authenticator_data: URL_SAFE_NO_PAD.encode(auth_data),
            signature: URL_SAFE_NO_PAD.encode(signature.as_ref()),
            user_handle: Some(URL_SAFE_NO_PAD.encode(user_handle)),
        },
        kind: "public-key".to_owned(),
    }
}

/// The daemon's recorded passkey; it makes none.
fn passkeys(exported: &'static str) -> Passkeys {
    Passkeys::new(
        move |challenge| Box::pin(async move { Ok(assert(exported, &challenge)) }),
        |_, _| Box::pin(async { Err("this test makes no passkey".to_owned()) }),
    )
}

/// The app over the browser profile `profile`, in a fresh element of the page.
fn mount(
    profile: &str,
    passkeys: Passkeys,
) -> (Element, leptos::mount::UnmountHandle<impl Mountable>) {
    let (root, handle, _) = mount_client(profile, passkeys);
    (root, handle)
}

/// [`mount`], with the app's client, which signs with `passkeys` as the app's does.
fn mount_client(
    profile: &str,
    passkeys: Passkeys,
) -> (
    Element,
    leptos::mount::UnmountHandle<impl Mountable>,
    Client,
) {
    let document = web_sys::window().unwrap().document().unwrap();
    // A test that failed never unmounted its app. Taken off the page, the app leaves the
    // keys to this one: its shortcut listener answers only while its shell is on the page.
    let left = document.query_selector_all("[data-test-root]").unwrap();
    for at in 0..left.length() {
        if let Some(old) = left.item(at) {
            old.unchecked_into::<Element>().remove();
        }
    }
    let root = document.create_element("div").unwrap();
    root.set_attribute("data-test-root", "").unwrap();
    document.body().unwrap().append_child(&root).unwrap();
    let client = Client::open_with_passkey(
        profile.to_owned(),
        "herder-web-test/0".into(),
        Arc::new(passkeys.clone()),
    )
    .unwrap();
    let app = client.clone();
    let handle = leptos::mount::mount_to(root.clone().unchecked_into::<HtmlElement>(), move || {
        view! { <App client=app passkeys=passkeys /> }
    });
    (root, handle, client)
}

/// The first element under `root` that `selector` matches, once there is one.
async fn find(root: &Element, selector: &str) -> Element {
    let started = js_sys::Date::now();
    loop {
        if let Some(found) = root.query_selector(selector).unwrap() {
            return found;
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "no {selector} after {TIMEOUT:?}; the page: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
}

/// The first element under `root` that `selector` matches and whose text has `text`, once
/// there is one.
async fn find_text(root: &Element, selector: &str, text: &str) -> Element {
    let started = js_sys::Date::now();
    loop {
        let all = root.query_selector_all(selector).unwrap();
        for at in 0..all.length() {
            let Some(node) = all.item(at) else { continue };
            if node.text_content().unwrap_or_default().contains(text) {
                return node.unchecked_into();
            }
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "no {selector} with {text:?} after {TIMEOUT:?}; the page: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
}

/// Once nothing under `root` matches `selector`.
async fn gone(root: &Element, selector: &str) {
    let started = js_sys::Date::now();
    while root.query_selector(selector).unwrap().is_some() {
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "{selector} still there after {TIMEOUT:?}; the page: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
}

/// Clicks the first element under `root` that `selector` matches, once there is one.
async fn click(root: &Element, selector: &str) {
    find(root, selector)
        .await
        .unchecked_into::<HtmlElement>()
        .click();
}

/// Signs in to the daemon on the welcome page, as a person pasting its address.
async fn sign_in(root: &Element, daemon: &Daemon) {
    paste(root, daemon.tunnel, daemon.fingerprint).await;
}

/// Signs in to the machine at `address` with `fingerprint`, on the welcome page or Add machine.
async fn paste(root: &Element, address: &str, fingerprint: &str) {
    type_into(&find(root, "textarea#paste").await, address);
    type_into(&find(root, "input#fingerprint").await, fingerprint);
    click(root, "button[data-action=passkey]").await;
}

/// Types `text` into the field, as a person pasting it.
fn type_into(field: &Element, text: &str) {
    if let Some(area) = field.dyn_ref::<HtmlTextAreaElement>() {
        area.set_value(text);
    } else {
        field.unchecked_ref::<HtmlInputElement>().set_value(text);
    }
    let init = web_sys::EventInit::new();
    init.set_bubbles(true);
    let input = web_sys::Event::new_with_event_init_dict("input", &init).unwrap();
    field.dispatch_event(&input).unwrap();
}

#[wasm_bindgen_test]
async fn a_person_signs_in_with_a_passkey_and_sees_their_machine() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    // A database of its own, so a run never finds an earlier one's machine.
    let profile = format!("herder-web-test-{}", js_sys::Date::now());

    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;

    // The window lists the machine in the sidebar, and its session on the Board.
    let row = find(&root, "nav.sidebar .machines button[data-host]").await;
    assert_eq!(row.text_content().unwrap().trim(), "browser-test");
    let session = format!(".board-section [data-session=\"{}\"]", daemon.session);
    find(&root, &session).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    // And under its machine.
    click(&root, "nav.sidebar .machines button[data-host]").await;
    find(
        &root,
        &format!("section.machine [data-session=\"{}\"]", daemon.session),
    )
    .await;
    drop(handle);
    root.remove();

    // Opened again, the browser's profile has the machine: no sign-in.
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    find(&root, &session).await;
    assert!(root.query_selector("textarea#paste").unwrap().is_none());
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_person_starts_a_session_answers_it_and_sees_its_reply_stream() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-session-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // New session: a chat on the machine, on the account whose script this test follows.
    click(&root, "button[data-action=new-session]").await;
    click(&root, "button[data-target=\"chat:browser-host\"]").await;
    click(&root, "button[data-action=model-menu]").await;
    let account = find(&root, "select#picker-account").await;
    account
        .unchecked_ref::<HtmlSelectElement>()
        .set_value("account-2");
    fire(&account, "change");
    type_into(&find(&root, "textarea.prompt").await, "Run the tests.");
    // Send is enabled once the page has the prompt.
    click(&root, "button.send[data-action=send]:enabled").await;

    // The draft becomes the session: the message, then the tool call waiting on its approval.
    find_text(
        &root,
        ".session-view[data-session] .entry.user",
        "Run the tests.",
    )
    .await;
    find_text(&root, ".entry.tool", "cargo test").await;
    find_text(&root, ".request-card.approval", "Run cargo test").await;
    click(&root, ".request-card.approval button[data-action=allow]").await;

    // Allowed, the tool runs; then the agent asks.
    find(&root, ".entry.tool .tool-state.done").await;
    find_text(&root, ".request-card.question", "Which database").await;
    click(&root, ".request-card.question button[data-choice=\"1\"]").await;

    // The reply streams in, then stands in the transcript; the turn ends.
    find_text(&root, ".entry.assistant.streaming", "All tests pass").await;
    let reply = find_text(&root, ".entry.assistant:not(.streaming)", "on Postgres.").await;
    assert!(reply.inner_html().contains("<strong>Postgres</strong>"));
    find(&root, ".entry.turn-end").await;
    assert!(root.query_selector(".request-card").unwrap().is_none());
    find_text(&root, ".entry.notice", "allowed Bash").await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn an_owner_adds_a_public_address_on_the_machine_page() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-machine-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    click(&root, "nav.sidebar .machines button[data-host]").await;

    // The page says how this browser reaches the machine: through its tunnel.
    find_text(&root, ".connection-card .kv-row", "Tunnel · WebSocket").await;
    find(&root, ".link-quality .stats").await;

    // The machine has no public address yet; the owner adds one, and the machine keeps it.
    find_text(&root, ".public-addresses", "None yet").await;
    type_into(
        &find(&root, ".public-addresses input[name=public-address]").await,
        "box.example.com:7447",
    );
    click(&root, "button[data-action=add-public-address]:enabled").await;
    let added = find_text(&root, ".public-addresses [data-address]", "box.example.com").await;
    assert!(
        root.query_selector(".public-addresses .error")
            .unwrap()
            .is_none()
    );

    // Removed, it is gone again.
    added
        .query_selector("button")
        .unwrap()
        .unwrap()
        .unchecked_into::<HtmlElement>()
        .click();
    find_text(&root, ".public-addresses", "None yet").await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn an_owner_adds_an_account_through_the_providers_own_login() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-account-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // Hub › Providers lists the machine's accounts by provider.
    click(&root, "button[data-action=hub]").await;
    click(&root, ".hub-tabs button[data-section=providers]").await;
    find_text(
        &root,
        ".provider[data-provider=fake] .session-title",
        "Account 1",
    )
    .await;

    // Add account: Codex, whose login the daemon fakes, on the machine, under a label.
    click(&root, "button[data-action=add-account]").await;
    let provider = find(&root, "select#account-provider").await;
    provider
        .unchecked_ref::<HtmlSelectElement>()
        .set_value("codex");
    fire(&provider, "change");
    find(
        &root,
        ".add-account .check-row[data-host=\"browser-host\"] input:checked",
    )
    .await;
    type_into(&find(&root, "input#account-label").await, "Web login");
    click(&root, "button[data-action=sign-in-account]:enabled").await;

    // The provider's own login runs on the machine: the page shows its link and the code it
    // asks for, and types the code back.
    let link = find_text(
        &root,
        ".login-panel a.login-link",
        "https://example.com/device",
    )
    .await;
    assert_eq!(link.get_attribute("target").as_deref(), Some("_blank"));
    find_text(&root, ".login-panel .login-output", "Code:").await;
    type_into(
        &find(&root, ".login-panel input[name=login-input]").await,
        "ABCD",
    );
    click(&root, "button[data-action=login-send]").await;
    find(&root, ".login-panel [data-state=done]").await;

    // The account joins the machine's list, and its page opens from it.
    let row = find_text(
        &root,
        ".provider[data-provider=codex] li[data-account]",
        "Web login",
    )
    .await;
    row.query_selector("button")
        .unwrap()
        .unwrap()
        .unchecked_into::<HtmlElement>()
        .click();
    find_text(&root, ".account-page .kv-row", "Provider login").await;

    // Removed from its page, it leaves the list; its login stays in Activity until cleared.
    click(&root, "button[data-action=remove-account]").await;
    click(&root, "button[data-action=confirm-remove]").await;
    find(&root, ".providers").await;
    let started = js_sys::Date::now();
    while root
        .query_selector(".provider[data-provider=codex]")
        .unwrap()
        .and_then(|list| list.text_content())
        .unwrap_or_default()
        .contains("Web login")
    {
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "the account stayed: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    drop(handle);
    root.remove();
}

/// Fires `kind` on `element`, as the browser does once a person changed it.
fn fire(element: &Element, kind: &str) {
    let init = web_sys::EventInit::new();
    init.set_bubbles(true);
    let event = web_sys::Event::new_with_event_init_dict(kind, &init).unwrap();
    element.dispatch_event(&event).unwrap();
}

/// Styles the page as `index.html` does, for a test that lays it out.
fn styled() {
    let document = web_sys::window().unwrap().document().unwrap();
    if document.get_element_by_id("herder-css").is_some() {
        return;
    }
    let style = document.create_element("style").unwrap();
    style.set_id("herder-css");
    let css = [
        include_str!("../style.css"),
        include_str!("../session.css"),
        include_str!("../terminal.css"),
        include_str!("../session-parts.css"),
    ];
    style.set_text_content(Some(&css.concat()));
    document.head().unwrap().append_child(&style).unwrap();
}

/// Types `line` into the terminal of `root` and presses Enter.
fn type_line(root: &Element, line: &str) {
    let input = root.query_selector(".terminal-input").unwrap().unwrap();
    type_into(&input, line);
    let init = web_sys::KeyboardEventInit::new();
    init.set_key("Enter");
    init.set_bubbles(true);
    init.set_cancelable(true);
    let enter =
        web_sys::KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init).unwrap();
    input.dispatch_event(&enter).unwrap();
}

/// The terminal's rows, as text.
fn terminal_rows(root: &Element) -> Vec<String> {
    let rows = root.query_selector_all(".terminal-row").unwrap();
    (0..rows.length())
        .filter_map(|at| rows.item(at)?.text_content())
        .collect()
}

/// The size the shell reports once asked with `stty size`, as `rows cols`, once it differs
/// from `not`.
async fn shell_size(root: &Element, not: Option<&str>) -> String {
    let started = js_sys::Date::now();
    type_line(root, "echo size=$(stty size)");
    loop {
        let size = terminal_rows(root)
            .iter()
            .rev()
            .find_map(|row| Some(row.trim_end().strip_prefix("size=")?.to_owned()))
            .filter(|size| size.starts_with(|c: char| c.is_ascii_digit()));
        if let Some(size) = size.filter(|size| Some(size.as_str()) != not) {
            return size;
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "the shell never told its size; the terminal: {:#?}",
            terminal_rows(root)
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
}

#[wasm_bindgen_test]
async fn an_owner_opens_types_in_resizes_and_detaches_a_terminal() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-terminal-{}", js_sys::Date::now());
    styled();
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    click(
        &root,
        &format!(
            ".board-section [data-session=\"{}\"] button",
            daemon.session
        ),
    )
    .await;

    // Terminal opens a shell in the session's worktree, with a fresh assertion by the passkey.
    click(&root, ".session-header button[data-action=terminal]").await;
    find(&root, ".terminal[data-state=attached]").await;
    let transcript = find(&root, ".session-view .transcript").await;
    assert!(
        transcript
            .unchecked_into::<HtmlElement>()
            .offset_parent()
            .is_none(),
        "the terminal shows in place of the transcript"
    );
    type_line(&root, "echo herder-$((6*7))");
    find_text(&root, ".terminal-row", "herder-42").await;

    // Narrower, the screen fits fewer columns, and the shell is told.
    let before = shell_size(&root, None).await;
    let screen = find(&root, ".terminal-screen").await;
    let fitted = screen.get_attribute("data-size").unwrap();
    screen
        .unchecked_ref::<HtmlElement>()
        .style()
        .set_property("max-width", &format!("{}px", screen.client_width() / 2))
        .unwrap();
    let started = js_sys::Date::now();
    while screen.get_attribute("data-size").unwrap() == fitted {
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "never refitted"
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    let after = shell_size(&root, Some(&before)).await;
    let cols = |size: &str| size.split(' ').nth(1).unwrap().parse::<u16>().unwrap();
    assert!(
        cols(&after) < cols(&before),
        "{after} is not narrower than {before}"
    );
    let (fit_cols, _) = screen
        .get_attribute("data-size")
        .unwrap()
        .split_once('x')
        .map(|(c, r)| (c.parse::<u16>().unwrap(), r.to_owned()))
        .unwrap();
    assert_eq!(cols(&after), fit_cols);

    // Chat detaches: the shell runs on, and Terminal attaches to it again, its output replayed.
    click(&root, ".session-header button[data-action=terminal]").await;
    let started = js_sys::Date::now();
    while root.query_selector(".terminal").unwrap().is_some() {
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "never detached"
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    find(&root, ".session-view:not(.terminal-open) .transcript").await;
    click(&root, ".session-header button[data-action=terminal]").await;
    find(&root, ".terminal[data-state=attached]").await;
    find_text(&root, ".terminal-row", "herder-42").await;

    // Its shell exits, and the pane says so.
    type_line(&root, "exit");
    find(
        &root,
        ".terminal[data-state=exited] button[data-action=new-shell]",
    )
    .await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_person_tours_a_session_with_every_part() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-tour-{}", js_sys::Date::now());
    let (root, handle, client) = mount_client(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    // The secret the tour asks for goes to the machine's hub: the browser adds it too.
    click(&root, "button[data-action=add-machine]").await;
    paste(&root, daemon.hub_tunnel, daemon.hub_fingerprint).await;
    find(
        &root,
        "nav.sidebar .machines button[data-host=\"browser-hub\"] .reach.online",
    )
    .await;
    click(&root, "button[data-action=board]").await;
    click(
        &root,
        &format!(".board-section [data-session=\"{}\"] button", daemon.tour),
    )
    .await;
    find(
        &root,
        &format!(".session-view[data-session=\"{}\"]", daemon.tour),
    )
    .await;

    // Its pull request, live, with its checks.
    let pr = find_text(
        &root,
        ".pr-strip [data-pr=\"7\"]",
        "Tour the session screens",
    )
    .await;
    assert!(pr.text_content().unwrap().contains("open"));
    find(&root, ".pr-strip [data-pr=\"7\"] .check.ok").await;

    // The sub-agent the CLI ran: a card, and its page with its own transcript.
    click(&root, ".sub-agent-card").await;
    find_text(&root, ".agent-page", "Three crates: web, core and daemon.").await;
    find_text(&root, ".agent-page .badge", "Completed").await;
    click(&root, ".agent-page button[aria-label=Close]").await;
    // Its items are the page's, not the transcript's.
    assert!(
        !root
            .query_selector(".transcript")
            .unwrap()
            .unwrap()
            .text_content()
            .unwrap()
            .contains("Three crates")
    );

    // The artifact it published, in the viewer: no public link, so its machine's file.
    find_text(&root, ".artifact-card", "No public link").await;
    click(&root, ".artifact-card").await;
    find_text(
        &root,
        ".artifact-viewer .artifact-text",
        "<h1>The tour</h1>",
    )
    .await;
    find(
        &root,
        ".artifact-viewer a[data-action=download][href^=\"blob:\"]",
    )
    .await;
    click(&root, ".artifact-viewer button[aria-label=Close]").await;

    // The child it started, done, and what it reported, in the inspector.
    find_text(&root, ".children-card", "Started 1 agent").await;
    find_text(&root, ".children-card .children-summary", "1 done").await;
    click(&root, ".agents-reported").await;
    find_text(
        &root,
        ".inspector .agent-report",
        "The docs are up to date.",
    )
    .await;
    click(&root, ".inspector [data-tab=details]").await;
    find_text(&root, ".inspector .tiles", "Turns").await;
    click(&root, ".inspector [data-tab=activity]").await;
    find_text(&root, ".inspector .moments", "Show me around.").await;

    // A checkpoint per message of theirs.
    let ticks = root.query_selector_all(".checkpoints .checkpoint").unwrap();
    assert_eq!(ticks.length(), 2);
    // Each shows the message and the agent's reply to it.
    find_text(
        &root,
        ".checkpoints [data-checkpoint=\"0\"] .checkpoint-reply",
        "Here is the tour.",
    )
    .await;
    click(&root, ".checkpoints [data-checkpoint=\"0\"]").await;
    find(&root, ".checkpoints [data-checkpoint=\"0\"].current").await;

    // Find, from the newest match.
    click(&root, "button[data-action=find]").await;
    type_into(&find(&root, ".find-bar input").await, "tour");
    find_text(&root, ".find-position", " of ").await;
    find(&root, ".entry.find-current").await;
    click(&root, "button[data-action=find]").await;

    // A message sent while the turn runs waits in the queue, and is taken back.
    type_into(
        &find(&root, "textarea.prompt").await,
        "And this one, after.",
    );
    click(&root, "button.send[data-action=send]:enabled").await;
    find_text(&root, ".queue-tray .queued", "And this one, after.").await;
    find_text(&root, ".queue-tray", "Runs after this turn").await;
    click(&root, ".queue-tray button[data-action=remove-queued]").await;
    gone(&root, ".queue-tray").await;

    // The secret it requested: the person stores its value on the machine's hub, in the set
    // the agent asked for, which storing creates; the card goes, and the hub keeps it.
    let card = find_text(&root, ".request-card.secret-request", "GITHUB_TOKEN").await;
    assert!(card.text_content().unwrap().contains("→ work"));
    type_into(&find(&root, "input#secret-value").await, "github_pat_test");
    click(&root, ".secret-request button[data-action=store]:enabled").await;
    gone(&root, ".request-card.secret-request").await;
    let listed = client
        .send(HostId::new("browser-hub"), CommandBody::ListSecrets)
        .await
        .unwrap();
    let CommandResult::Secrets { secrets, .. } = listed else {
        panic!("expected the hub's secrets, got {listed:?}");
    };
    assert!(
        secrets
            .iter()
            .any(|secret| secret.set == "work" && secret.name == "GITHUB_TOKEN"),
        "the hub has no work/GITHUB_TOKEN: {secrets:?}"
    );
    assert!(!root.inner_html().contains("github_pat_test"));
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_member_sees_no_terminal_and_is_refused_one() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-member-{}", js_sys::Date::now());
    let (root, handle, client) = mount_client(&profile, passkeys(daemon.member_passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    let session = find(
        &root,
        &format!(
            ".board-section [data-session=\"{}\"] button",
            daemon.session
        ),
    )
    .await;
    session.unchecked_into::<HtmlElement>().click();

    // The session opens for them to drive, with no terminal anywhere.
    find(&root, ".session-view .session-header h1").await;
    find(&root, ".session-view textarea.prompt").await;
    for selector in ["[data-action=terminal]", ".terminal", ".terminal-toggle"] {
        assert!(
            root.query_selector(selector).unwrap().is_none(),
            "a member sees {selector}: {}",
            root.inner_html()
        );
    }

    // Forced, the machine refuses them a shell, and attaching to one.
    let host = HostId::new("browser-host");
    let forbidden = |result: Result<herder_client_core::TerminalStream, Error>| match result {
        Err(Error::Rejected { info }) => assert_eq!(info.code, ErrorCode::Forbidden, "{info:?}"),
        Err(other) => panic!("expected forbidden, got {other:?}"),
        Ok(_) => panic!("a member got a terminal"),
    };
    forbidden(
        client
            .open_terminal(host.clone(), SessionId::new(daemon.session), 80, 24)
            .await,
    );
    forbidden(
        client
            .attach_terminal(host, TerminalId::new("any-terminal"))
            .await,
    );
    drop(handle);
    root.remove();
}

/// Picks `value` in the select `selector`, as a person does.
async fn select(root: &Element, selector: &str, value: &str) {
    let field = find(root, selector).await;
    field.unchecked_ref::<HtmlSelectElement>().set_value(value);
    fire(&field, "change");
}

#[wasm_bindgen_test]
async fn a_person_adds_a_slack_bot_whose_tokens_go_to_the_hub() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let now = js_sys::Date::now() as u64;
    let profile = format!("herder-web-bot-{now}");
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    // The hub keeps the bot's tokens: the browser adds it too.
    click(&root, "button[data-action=add-machine]").await;
    paste(&root, daemon.hub_tunnel, daemon.hub_fingerprint).await;
    find(
        &root,
        "nav.sidebar .machines button[data-host=\"browser-hub\"] .reach.online",
    )
    .await;

    // Integrations: Slack has no bot yet, so its row sets one up.
    click(&root, "button[data-action=integrations]").await;
    find_text(&root, "button[data-integration=slack]", "Not set up").await;
    click(&root, "button[data-integration=slack]").await;
    let sheet = find(&root, "[data-sheet=add-bot]").await;
    select(&sheet, "select#bot-machine", "browser-host").await;
    let name = format!("Trash can {now}");
    type_into(&find(&sheet, "input#bot-name").await, &name);
    // A wrong token is refused before anything is sent.
    type_into(&find(&sheet, "input#bot-token").await, "nope");
    type_into(&find(&sheet, "input#bot-app-token").await, "xapp-1-test");
    click(&sheet, "button[data-action=save-bot]").await;
    find_text(&sheet, ".status.error", "starts with xoxb-").await;
    type_into(&find(&sheet, "input#bot-token").await, "xoxb-1-test");
    type_into(&find(&sheet, "input#bot-app-token").await, "xapp-1-test");
    click(&sheet, "button[data-action=save-bot]:enabled").await;

    // Saved, the sheet closes and Slack lists the bot; its page says where it runs.
    find_text(&root, "button[data-integration=slack]", "workspace").await;
    assert!(
        root.query_selector("[data-sheet=add-bot]")
            .unwrap()
            .is_none()
    );
    click(&root, "button[data-integration=slack]").await;
    let bot_id = format!("trash-can-{now}");
    click(&root, &format!("button[data-bot=\"{bot_id}\"]")).await;
    find_text(&root, ".bot-page", "Slack bot on browser-test").await;
    // The bot names its tokens by the hub's secret set, never by their values.
    find_text(
        &root,
        ".bot-page .facts",
        &format!("bot-{bot_id}/BOT_TOKEN"),
    )
    .await;
    assert!(!root.inner_html().contains("xoxb-1-test"));

    // A person added is the bot's first, so its owner.
    type_into(
        &find(&root, ".add-person input[name=member]").await,
        "u012ab3cd",
    );
    type_into(&find(&root, ".add-person input[name=person]").await, "Sam");
    click(&root, ".add-person button[data-action=add-person]").await;
    let sam = find(&root, "[data-person=U012AB3CD] select").await;
    assert_eq!(sam.unchecked_ref::<HtmlSelectElement>().value(), "Owner");
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_person_writes_a_skill_and_edits_it() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let now = js_sys::Date::now() as u64;
    let profile = format!("herder-web-skill-{now}");
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // The library: a new skill.
    click(&root, "button[data-action=skills]").await;
    click(&root, "button[data-action=new-skill]").await;
    let sheet = find(&root, "[data-sheet=skill-editor]").await;
    let name = format!("review-{now}");
    type_into(&find(&sheet, "input#skill-name").await, &name);
    type_into(
        &find(&sheet, "input#skill-description").await,
        "Review a pull request",
    );
    type_into(
        &find(&sheet, "textarea#skill-instructions").await,
        "Read the diff, then comment.",
    );
    click(&sheet, "button[data-action=save-skill]:enabled").await;
    // Another sheet opened before the machine answers stays open once it has.
    click(&root, "button[data-action=import-skill]").await;
    let row = format!("[data-skill=\"{name}\"]");
    find_text(
        &root,
        &format!("{row} .skill-description"),
        "Review a pull request",
    )
    .await;
    gloo_timers::future::sleep(Duration::from_secs(1)).await;
    let import = root
        .query_selector("[data-sheet=skill-import]")
        .unwrap()
        .expect("the finished save closed the import sheet");
    click(&import, "button[data-action=cancel]").await;

    // Edited, it is replaced once the person confirms what goes.
    click(&root, &format!("{row} button[data-action=edit-skill]")).await;
    let sheet = find(&root, "[data-sheet=skill-editor]").await;
    find_text(&sheet, ".callout.warning", "replaces the skill").await;
    type_into(
        &find(&sheet, "input#skill-description").await,
        "Review a pull request carefully",
    );
    click(&sheet, "button[data-action=save-skill]:enabled").await;
    let confirm = find(&root, "[data-sheet=confirm]").await;
    find_text(&confirm, ".consequences", "Its other files are deleted.").await;
    click(&confirm, "button[data-action=confirm]").await;
    find_text(
        &root,
        &format!("{row} .skill-description"),
        "Review a pull request carefully",
    )
    .await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_shortcut_opens_the_cheat_sheet_and_a_page() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-keys-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    press("?");
    find_text(
        &root,
        "[data-sheet=cheat-sheet] [data-shortcut=skills]",
        "4",
    )
    .await;
    click(&root, "[data-sheet=cheat-sheet] button[data-action=cancel]").await;
    press("4");
    find(&root, ".skills [data-tab=library]").await;
    drop(handle);
    root.remove();
}

/// Presses `key` with the focus on the page, not in a field.
fn press(key: &str) {
    let init = web_sys::KeyboardEventInit::new();
    init.set_key(key);
    init.set_bubbles(true);
    init.set_cancelable(true);
    let event =
        web_sys::KeyboardEvent::new_with_keyboard_event_init_dict("keydown", &init).unwrap();
    web_sys::window()
        .unwrap()
        .document()
        .unwrap()
        .body()
        .unwrap()
        .dispatch_event(&event)
        .unwrap();
}

#[wasm_bindgen_test]
async fn an_owner_adds_a_login_to_the_hub_through_its_proxy() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-hub-login-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    paste(&root, daemon.hub_tunnel, daemon.hub_fingerprint).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // The Hub lists the hub; its page has the owner's Logins tab.
    click(&root, "button[data-action=hub]").await;
    find_text(&root, ".hub-entry", "browser-hub").await;
    click(&root, ".hub-entry button[data-action=open-hub]").await;
    find(&root, ".hub-page").await;
    click(&root, "button[data-tab=logins]").await;

    // Adding a login: the proxy starts the provider's sign-in, the browser shows its URL, and
    // the address the provider sent the browser to finishes it.
    click(&root, "button[data-action=add-login]").await;
    click(&root, "button[data-action=start-login]:enabled").await;
    let link = find(&root, "a[data-action=open-sign-in]").await;
    let url = link.get_attribute("href").unwrap_or_default();
    assert!(url.starts_with("https://claude.example/oauth"), "{url}");
    type_into(
        &find(&root, "input#login-redirect").await,
        "http://localhost:54545/callback?code=good&state=state1",
    );
    click(&root, "button[data-action=finish-login]:enabled").await;

    // The sheet closes once the hub holds it, by the account it signed in as.
    gone(&root, ".add-login").await;
    find_text(&root, ".hub-logins [data-login]", "ada@example.com").await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn an_owner_turns_on_scheduled_jobs_and_adds_a_job() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-hub-jobs-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    paste(&root, daemon.hub_tunnel, daemon.hub_fingerprint).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // One hub: Scheduled jobs opens its jobs. Off, the owner turns it on; a rerun against the
    // same hub finds it on already.
    click(&root, "button[data-action=jobs]").await;
    let either = "button[data-action=turn-on-jobs], button[data-action=new-job]";
    if find(&root, either)
        .await
        .get_attribute("data-action")
        .as_deref()
        == Some("turn-on-jobs")
    {
        click(&root, "button[data-action=turn-on-jobs]").await;
    }
    click(&root, "button[data-action=new-job]").await;

    // A job: every day at 03:00, the editor's default, on a project typed in.
    let name = format!("Nightly check {}", js_sys::Date::now());
    type_into(&find(&root, "input#job-name").await, &name);
    type_into(
        &find(&root, "textarea#job-prompt").await,
        "Run the nightly job.",
    );
    type_into(
        &find(&root, "input#job-project").await,
        "github.com/herder-sh/demo",
    );
    find_text(&root, ".job-editor .caption", "Every day at 03:00").await;
    click(&root, "button[data-action=save-job]:enabled").await;

    // The list has it, with its schedule in words; its page says its schedule and project.
    let row = find_text(&root, ".jobs-list [data-job]", &name).await;
    assert!(
        row.text_content()
            .unwrap_or_default()
            .contains("Every day at 03:00"),
        "{}",
        row.inner_html()
    );
    gone(&root, ".job-editor").await;
    row.query_selector("button")
        .unwrap()
        .unwrap()
        .unchecked_into::<HtmlElement>()
        .click();
    find_text(&root, ".job-page .kv-row", "demo").await;
    find_text(&root, ".job-page .kv-row", "Every day at 03:00").await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_person_starts_a_session_in_a_browsed_folder_with_a_skill_and_sorts_the_lists() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-lists-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // New session › Add project: the machine's folders, browsed from a typed path, the
    // repository first and marked.
    click(&root, "button[data-action=new-session]").await;
    click(&root, "button[data-action=new-project]").await;
    find(&root, ".folder-browser .folder-path").await;
    type_into(
        &find(&root, "input#project-path").await,
        &format!("{}/", daemon.folders),
    );
    find(&root, ".folder-row[data-folder=notes]").await;
    let first = find(&root, ".folder-list .folder-row").await;
    assert_eq!(first.get_attribute("data-folder").as_deref(), Some("web"));
    find_text(&root, ".folder-row.repo[data-folder=web]", "repository").await;
    click(&root, ".folder-row[data-folder=web] .folder-pick").await;
    find(&root, ".folder-row.picked[data-folder=web]").await;
    let picked = find(&root, "input#project-path").await;
    assert_eq!(
        picked.unchecked_ref::<HtmlInputElement>().value(),
        format!("{}/web", daemon.folders)
    );
    click(&root, "button[data-action=add-project]:enabled").await;

    // The draft is in the new project, on the account whose script this test follows.
    find_text(&root, ".draft-heading", "web on browser-test").await;
    click(&root, "button[data-action=model-menu]").await;
    select(&root, "select#picker-account", "account-5").await;

    // `$` offers the machine's skills; the one picked goes in as a mention.
    let prompt = find(&root, "textarea.prompt").await;
    type_into(&prompt, "$rev");
    find_text(
        &root,
        ".skill-picker [data-skill=review]",
        "Review the change for bugs",
    )
    .await;
    click(&root, ".skill-picker [data-skill=review]").await;
    let prompt = prompt.unchecked_into::<HtmlTextAreaElement>();
    let started = js_sys::Date::now();
    while prompt.value() != "$review " || root.query_selector(".skill-picker").unwrap().is_some() {
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "the mention was not completed: {:?}",
            prompt.value()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    type_into(&prompt, "$review Check the web app.");
    click(&root, "button.send[data-action=send]:enabled").await;

    // The session starts in the project, and the agent got the mention.
    find_text(
        &root,
        ".session-view[data-session] .entry.user",
        "$review Check the web app.",
    )
    .await;
    find_text(&root, ".entry.assistant", "Reviewed: no bugs found.").await;
    let session = find(&root, ".session-view[data-session]")
        .await
        .get_attribute("data-session")
        .unwrap();

    // The project's sessions list it.
    let project = find_text(&root, "nav.sidebar .projects button[data-project]", "web").await;
    project.unchecked_into::<HtmlElement>().click();
    find(
        &root,
        &format!(".board-section [data-session=\"{session}\"]"),
    )
    .await;

    // The Board, sorted by project, heads it with the project's name.
    click(&root, "button[data-action=board]").await;
    find_text(&root, ".pane-header h1", "Board").await;
    select(&root, "select[data-action=sort]", "Project").await;
    let heading = find_text(&root, ".board-section .section-heading", "web").await;
    let section = heading.parent_element().unwrap();
    assert!(
        section
            .query_selector(&format!("[data-session=\"{session}\"]"))
            .unwrap()
            .is_some(),
        "the session is not under its project: {}",
        root.inner_html()
    );
    // By creation again, the sections are days.
    select(&root, "select[data-action=sort]", "Created").await;
    find_text(&root, ".board-section .section-heading", "Today").await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn a_person_explores_the_demo_and_leaves_it() {
    // A fresh browser, signed in to nothing: no daemon needed.
    let profile = format!("herder-web-demo-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys("unused"));
    click(&root, "button[data-action=explore-demo]").await;

    // The demo's window, under its band, with its projects and chats.
    find_text(&root, ".demo-banner", "Sample machines and sessions").await;
    find_text(&root, "nav.sidebar .projects button[data-project]", "web").await;
    click(&root, "button[data-action=chats]").await;
    find_text(&root, ".pane-header h1", "Chats").await;
    find(&root, ".board-section [data-session]").await;

    // Leaving it shows the welcome page again.
    click(&root, "button[data-action=leave-demo]").await;
    find(&root, "textarea#paste").await;
    assert!(root.query_selector(".demo-banner").unwrap().is_none());
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn an_app_taken_off_the_page_leaves_the_keys_to_the_one_on_it() {
    // Two demo windows, no daemon needed. The first is taken off the page without being
    // unmounted, as a test that failed leaves its app.
    let profile = format!("herder-web-left-{}", js_sys::Date::now());
    let (left, left_handle) = mount(&profile, passkeys("unused"));
    click(&left, "button[data-action=explore-demo]").await;
    find(&left, ".demo-banner").await;
    left.remove();

    let profile = format!("herder-web-kept-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys("unused"));
    click(&root, "button[data-action=explore-demo]").await;
    find(&root, ".demo-banner").await;
    press("?");
    find(&root, "[data-sheet=cheat-sheet]").await;
    drop((left_handle, handle));
    root.remove();
}

/// A CBOR head of `major` type with argument `len`.
fn cbor(major: u8, len: usize) -> Vec<u8> {
    match u8::try_from(len) {
        Ok(len) if len < 24 => vec![major << 5 | len],
        Ok(len) => vec![major << 5 | 24, len],
        Err(_) => {
            let mut head = vec![major << 5 | 25];
            head.extend(u16::try_from(len).unwrap().to_be_bytes());
            head
        }
    }
}

fn cbor_bytes(value: &[u8]) -> Vec<u8> {
    let mut encoded = cbor(2, value.len());
    encoded.extend(value);
    encoded
}

fn cbor_text(value: &str) -> Vec<u8> {
    let mut encoded = cbor(3, value.len());
    encoded.extend(value.as_bytes());
    encoded
}

/// Creates a passkey from `creation`, as a platform authenticator on `herder.sh` would: its
/// registration, and the passkey exported as [`assert`] signs with it.
fn create(creation: &PasskeyCreation) -> (PasskeyRegistration, String) {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let mut credential_id = [0u8; 16];
    rng.fill(&mut credential_id).unwrap();
    let client_data = serde_json::to_vec(&serde_json::json!({
        "type": "webauthn.create",
        "challenge": creation.challenge,
        "origin": "https://herder.sh",
        "crossOrigin": false,
    }))
    .unwrap();
    // The RP id hash; user present and verified, backed up, attested; counter 0; no AAGUID.
    let mut auth_data = digest(&SHA256, PASSKEY_RP_ID.as_bytes()).as_ref().to_vec();
    auth_data.push(0x01 | 0x04 | 0x08 | 0x10 | 0x40);
    auth_data.extend([0; 4]);
    auth_data.extend([0; 16]);
    auth_data.extend(16u16.to_be_bytes());
    auth_data.extend(credential_id);
    // The public key as a COSE_Key: EC2, ES256, P-256, x, y.
    let point = key.public_key().as_ref();
    auth_data.extend(cbor(5, 5));
    auth_data.extend([0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21]);
    auth_data.extend(cbor_bytes(&point[1..33]));
    auth_data.push(0x22);
    auth_data.extend(cbor_bytes(&point[33..65]));
    let mut attestation = cbor(5, 3);
    attestation.extend(cbor_text("fmt"));
    attestation.extend(cbor_text("none"));
    attestation.extend(cbor_text("attStmt"));
    attestation.extend(cbor(5, 0));
    attestation.extend(cbor_text("authData"));
    attestation.extend(cbor_bytes(&auth_data));
    let id = URL_SAFE_NO_PAD.encode(credential_id);
    let exported = format!(
        "{id}.{}.{}",
        URL_SAFE_NO_PAD.encode(pkcs8.as_ref()),
        creation.user_handle
    );
    let registration = PasskeyRegistration {
        id: id.clone(),
        raw_id: id,
        response: RegistrationResponse {
            client_data_json: URL_SAFE_NO_PAD.encode(client_data),
            attestation_object: URL_SAFE_NO_PAD.encode(attestation),
        },
        kind: "public-key".to_owned(),
    };
    (registration, exported)
}

/// The passkeys of someone new to herder: none until they create one, then that one.
fn new_passkeys() -> Passkeys {
    let made: Arc<Mutex<Option<String>>> = Arc::default();
    let signs = Arc::clone(&made);
    Passkeys::new(
        move |challenge| {
            let made = signs.lock().unwrap().clone();
            Box::pin(async move {
                let made = made.ok_or("No passkey was chosen.")?;
                Ok(assert(&made, &challenge))
            })
        },
        move |creation, _| {
            let (registration, exported) = create(&creation);
            *made.lock().unwrap() = Some(exported);
            Box::pin(async move { Ok(registration) })
        },
    )
}

/// The value of the text field `selector` under `root`, once it has one.
async fn value_of(root: &Element, selector: &str) -> String {
    let started = js_sys::Date::now();
    loop {
        let field = find(root, selector).await;
        let value = field.unchecked_ref::<HtmlTextAreaElement>().value();
        if !value.is_empty() {
            return value;
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "{selector} stayed empty; the page: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
}

#[wasm_bindgen_test]
async fn an_owner_invites_a_member_who_joins_from_another_browser() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let stamp = js_sys::Date::now();
    let owner_profile = format!("herder-web-owner-{stamp}");
    let (owner, owner_handle) = mount(&owner_profile, passkeys(daemon.passkey));
    sign_in(&owner, &daemon).await;
    find(&owner, "nav.sidebar .machines .reach.online").await;

    // People lists the owner; Invite makes a link for the machine they own.
    click(&owner, "button[data-action=people]").await;
    find_text(&owner, ".people li[data-person]", "You").await;
    click(&owner, "button[data-action=invite]").await;
    find(
        &owner,
        "[data-sheet=invite] input[data-machine=\"browser-host\"]:checked",
    )
    .await;
    click(&owner, "button[data-action=create-invite]:enabled").await;
    let link = value_of(&owner, "textarea[data-link=invite]").await;
    assert!(link.starts_with("herder://invite?"), "{link}");
    assert!(link.contains("role=member"), "{link}");
    click(&owner, "[data-sheet=invite] button[data-action=cancel]").await;

    // A browser whose machines know the person offers the passkey they have, not a new one.
    click(&owner, "button[data-action=add-machine]").await;
    type_into(&find(&owner, "textarea#paste").await, &link);
    find_text(&owner, "button[data-action=join]", "Join with your passkey").await;
    assert!(owner.query_selector("input#join-name").unwrap().is_none());

    // In another browser profile, someone new pastes it and joins with a new passkey.
    let name = format!("Lina {stamp}");
    let member_profile = format!("herder-web-member-{stamp}");
    let (member, member_handle) = mount(&member_profile, new_passkeys());
    type_into(&find(&member, "textarea#paste").await, &link);
    type_into(&find(&member, "input#join-name").await, &name);
    click(&member, "button[data-action=join]").await;
    let row = find(&member, "nav.sidebar .machines button[data-host]").await;
    assert_eq!(row.text_content().unwrap().trim(), "browser-test");

    // The owner sees them among the people, as a member.
    click(&owner, "button[data-action=board]").await;
    click(&owner, "button[data-action=people]").await;
    let joined = find_text(&owner, ".people li[data-person]", &name).await;
    let role = joined
        .query_selector("select.value-menu")
        .unwrap()
        .expect("a role menu");
    assert_eq!(role.unchecked_ref::<HtmlSelectElement>().value(), "member");
    drop((owner_handle, member_handle));
    owner.remove();
    member.remove();
}

#[wasm_bindgen_test]
async fn a_terminal_signs_in_once_the_web_app_approves_its_code() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let stamp = js_sys::Date::now();
    let profile = format!("herder-web-approver-{stamp}");
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // A terminal asks to sign in, as `herder login` does, and shows its code.
    let code: Arc<Mutex<Option<String>>> = Arc::default();
    let signed_in: Arc<Mutex<Option<Result<String, String>>>> = Arc::default();
    let terminal = Client::open(
        format!("herder-web-terminal-{stamp}"),
        "herder-tui/0".into(),
    )
    .unwrap();
    let (shown, done) = (Arc::clone(&code), Arc::clone(&signed_in));
    let target = FleetMachine::at(
        vec![daemon.tunnel.to_owned()],
        daemon.fingerprint.to_owned(),
    );
    wasm_bindgen_futures::spawn_local(async move {
        let machine = terminal
            .log_in(target, move |code, _| {
                *shown.lock().unwrap() = Some(code.to_owned())
            })
            .await;
        *done.lock().unwrap() = Some(machine.map(|m| m.name).map_err(|e| e.to_string()));
    });
    let started = js_sys::Date::now();
    let code = loop {
        if let Some(code) = code.lock().unwrap().clone() {
            break code;
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "no login code"
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    };

    // The person types it under You › Approve a sign-in, checks it and approves.
    click(&root, "button[data-action=you]").await;
    click(&root, "button[data-action=approve]").await;
    type_into(&find(&root, "textarea#approve-paste").await, &code);
    click(&root, "button[data-action=continue]").await;
    find_text(&root, ".approval h2", "Sign in a terminal on browser-test").await;
    find(&root, &format!(".code-halves[data-code=\"{code}\"]")).await;
    click(&root, "button[data-action=approve-request]").await;
    find_text(
        &root,
        ":not(.hidden) > .approval.done h2",
        "The terminal on browser-test is signed in",
    )
    .await;

    // The terminal is signed in.
    let started = js_sys::Date::now();
    loop {
        if let Some(result) = signed_in.lock().unwrap().clone() {
            assert_eq!(result, Ok("browser-test".to_owned()));
            break;
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "not signed in"
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    drop(handle);
    root.remove();
}

/// Adds the daemon's hub, then a Telegram bot named after `now` on the daemon, and opens its
/// page: the bot's id. Telegram, so that Slack has no bot until the test that adds one.
async fn add_telegram_bot(root: &Element, daemon: &Daemon, now: u64) -> String {
    click(root, "button[data-action=add-machine]").await;
    paste(root, daemon.hub_tunnel, daemon.hub_fingerprint).await;
    find(
        root,
        "nav.sidebar .machines button[data-host=\"browser-hub\"] .reach.online",
    )
    .await;
    click(root, "button[data-action=integrations]").await;
    click(root, "button[data-integration=telegram]").await;
    // Telegram opens its bots once it has one, else the sheet that adds one.
    let started = js_sys::Date::now();
    loop {
        if root
            .query_selector("[data-sheet=add-bot]")
            .unwrap()
            .is_some()
        {
            break;
        }
        if let Some(add) = root.query_selector("button[data-action=add-bot]").unwrap() {
            add.unchecked_into::<HtmlElement>().click();
            break;
        }
        assert!(js_sys::Date::now() - started < TIMEOUT.as_millis() as f64);
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    let sheet = find(root, "[data-sheet=add-bot]").await;
    select(&sheet, "select#bot-machine", "browser-host").await;
    select(&sheet, "select#bot-chat", "telegram").await;
    type_into(
        &find(&sheet, "input#bot-name").await,
        &format!("Memo {now}"),
    );
    type_into(&find(&sheet, "input#bot-token").await, "123:telegram-test");
    click(&sheet, "button[data-action=save-bot]:enabled").await;
    let bot_id = format!("memo-{now}");
    // Saved, the sheet closes; from the catalog, Telegram's row opens its bots.
    let started = js_sys::Date::now();
    while root
        .query_selector("[data-sheet=add-bot]")
        .unwrap()
        .is_some()
    {
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "the bot was not added: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    if let Some(row) = root
        .query_selector("button[data-integration=telegram]")
        .unwrap()
    {
        // The sheet closes only once the bot is listed, so the row opens its bots at once
        // and no longer offers to set Telegram up.
        assert!(
            row.query_selector("[data-action=set-up]")
                .unwrap()
                .is_none(),
            "Telegram still offers to set up once its bot was saved"
        );
        row.unchecked_into::<HtmlElement>().click();
    }
    click(root, &format!("button[data-bot=\"{bot_id}\"]")).await;
    find_text(root, ".bot-page", "Telegram bot on browser-test").await;
    bot_id
}

#[wasm_bindgen_test]
async fn an_owner_sets_a_persons_switches_and_adds_a_fact_to_a_bots_memory() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let now = js_sys::Date::now() as u64;
    let profile = format!("herder-web-memory-{now}");
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    add_telegram_bot(&root, &daemon, now).await;

    // A person, then their sheet: turning on Get notified makes their role a custom one.
    type_into(
        &find(&root, ".add-person input[name=member]").await,
        "u0kim",
    );
    type_into(&find(&root, ".add-person input[name=person]").await, "Kim");
    click(&root, ".add-person button[data-action=add-person]").await;
    click(&root, "[data-person=U0KIM] button[data-action=open-person]").await;
    let sheet = find(&root, "[data-sheet=bot-person]").await;
    click(&sheet, "[data-switch=notify] input").await;
    find_text(&root, "[data-sheet=bot-person] [data-role]", "Role: Custom").await;
    click(&root, "[data-sheet=bot-person] button[data-action=done]").await;

    // The bot remembers nothing yet; a fact added stays, and the page counts it.
    find_text(&root, "button[data-action=open-memory]", "Nothing yet").await;
    click(&root, "button[data-action=open-memory]").await;
    let sheet = find(&root, "[data-sheet=bot-knowledge]").await;
    type_into(
        &find(&sheet, "input[name=fact]").await,
        "Ada leads the payments team",
    );
    click(&sheet, "button[data-action=add-fact]").await;
    let fact = find_text(&sheet, "[data-fact]", "Ada leads the payments team").await;
    assert!(
        fact.text_content()
            .unwrap_or_default()
            .contains("Added by an owner")
    );
    click(&sheet, "button[data-action=done]").await;
    find_text(&root, "button[data-action=open-memory]", "1 fact").await;
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn an_owner_renames_a_project_and_sets_its_setup_command() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let now = js_sys::Date::now() as u64;
    let profile = format!("herder-web-project-{now}");
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;

    // The machine's page lists its project, which opens its settings.
    click(
        &root,
        "nav.sidebar .machines button[data-host=\"browser-host\"]",
    )
    .await;
    click(&root, ".projects-card button[data-project]").await;
    let page = find(&root, ".project-settings").await;
    find_text(&page, ".project-head", "On 1 machine").await;

    // Renamed, the machine lists it by its new name.
    let name = format!("App {now}");
    type_into(&find(&page, "input[name=project-name]").await, &name);
    click(&page, "button[data-action=save-name]").await;
    find_text(&root, ".project-head h2", &name).await;

    // A setup command saved is what the machine has next.
    type_into(
        &find(&root, ".project-settings input[name=setup-command]").await,
        "make setup",
    );
    click(&root, ".project-settings button[data-action=save-setup]").await;
    let started = js_sys::Date::now();
    loop {
        let field = find(&root, ".project-settings input[name=setup-command]").await;
        // The form is drawn afresh from what the machine lists once it took the change.
        if field.unchecked_ref::<HtmlInputElement>().value() == "make setup"
            && field.get_attribute("data-saved").as_deref() == Some("make setup")
        {
            break;
        }
        assert!(
            js_sys::Date::now() - started < TIMEOUT.as_millis() as f64,
            "the setup command was not saved: {}",
            root.inner_html()
        );
        gloo_timers::future::sleep(Duration::from_millis(50)).await;
    }
    drop(handle);
    root.remove();
}

#[wasm_bindgen_test]
async fn the_hub_area_holds_devices_machines_and_providers_and_old_places_open_in_it() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    let profile = format!("herder-web-hub-area-{}", js_sys::Date::now());
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    sign_in(&root, &daemon).await;
    find(&root, "nav.sidebar .machines .reach.online").await;
    // One Hub entry: no separate Providers or All machines.
    assert!(
        root.query_selector("nav.sidebar button[data-action=providers]")
            .unwrap()
            .is_none()
    );
    let sidebar = root
        .query_selector("nav.sidebar")
        .unwrap()
        .expect("the sidebar")
        .text_content()
        .unwrap_or_default();
    assert!(!sidebar.contains("All machines"), "{sidebar}");
    let selected = |section: &'static str| {
        format!(".hub-tabs button[data-section={section}][aria-current=page]")
    };
    click(&root, "nav.sidebar button[data-action=hub]").await;
    find(&root, &selected("overview")).await;

    // Each tab shows its section.
    click(&root, ".hub-tabs button[data-section=devices]").await;
    find(&root, &selected("devices")).await;
    find(&root, "button[data-action=add-device]").await;
    assert!(
        root.query_selector("button[data-action=add-passkey]")
            .unwrap()
            .is_none()
    );
    click(&root, ".hub-tabs button[data-section=machines]").await;
    find(&root, &selected("machines")).await;
    click(&root, ".hub-tabs button[data-section=providers]").await;
    find(&root, &selected("providers")).await;
    find_text(
        &root,
        ".provider[data-provider=fake] .session-title",
        "Account 1",
    )
    .await;

    // The old places open inside it, under their tab: an account's page, the Machines
    // shortcut, a machine's page, and Add machine.
    click(&root, ".provider[data-provider=fake] button.task-row").await;
    find(&root, ".account-page").await;
    find(&root, &selected("providers")).await;
    click(&root, "button[data-action=board]").await;
    gone(&root, ".hub-tabs").await;
    press("2");
    find(&root, &selected("machines")).await;
    find(&root, "nav.sidebar button[data-action=hub].selected").await;
    click(&root, "nav.sidebar .machines button[data-host]").await;
    find(&root, ".machine-page").await;
    find(&root, &selected("machines")).await;
    assert!(
        root.query_selector("nav.sidebar button[data-action=hub].selected")
            .unwrap()
            .is_none(),
        "only the machine's own row is marked"
    );
    click(&root, "nav.sidebar button[data-action=add-machine]").await;
    find(&root, "textarea#paste").await;
    find(&root, &selected("machines")).await;
    // And You keeps its own devices too.
    click(&root, "nav.sidebar button[data-action=you]").await;
    find(&root, "button[data-action=add-passkey]").await;
    gone(&root, ".hub-tabs").await;
    drop(handle);
    root.remove();
}
