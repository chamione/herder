//! The web app in a headless browser, against a real daemon with the fake adapter: a person
//! pastes the daemon's address and fingerprint on the welcome page, signs in with their
//! passkey, and sees the machine and its session in the window; opened again, the app shows
//! them without signing in. Then they start a session, send it a message, answer its approval
//! and its question, and watch its reply stream in. On the machine's page they add a public
//! address; under Providers they add an account through the provider's own login, which runs
//! on the machine, and remove it again from its page.
//!
//! The daemon is herder-client-core's `examples/browser_daemon.rs`, which a browser cannot
//! start: run it first and build this test with the `HERDER_BROWSER_*` lines it prints in the
//! environment, as `ci` does. Built without them, the test passes without connecting anywhere.
//! The passkey is the daemon's recorded test passkey, signed here as a platform authenticator on
//! `herder.sh` would, since WebAuthn for `herder.sh` works only on a `herder.sh` page.

#![cfg(target_arch = "wasm32")]

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use herder_client_core::Client;
use herder_protocol::{AssertionResponse, PASSKEY_RP_ID, PasskeyAssertion, PasskeyChallenge};
use herder_web::{App, Passkeys};
use leptos::prelude::*;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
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
    session: &'static str,
}

fn daemon() -> Option<Daemon> {
    Some(Daemon {
        tunnel: option_env!("HERDER_BROWSER_TUNNEL")?,
        fingerprint: option_env!("HERDER_BROWSER_FINGERPRINT")?,
        passkey: option_env!("HERDER_BROWSER_PASSKEY")?,
        session: option_env!("HERDER_BROWSER_SESSION")?,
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
    let document = web_sys::window().unwrap().document().unwrap();
    let root = document.create_element("div").unwrap();
    document.body().unwrap().append_child(&root).unwrap();
    let client = Client::open(profile.to_owned(), "herder-web-test/0".into()).unwrap();
    let handle = leptos::mount::mount_to(root.clone().unchecked_into::<HtmlElement>(), move || {
        view! { <App client=client passkeys=passkeys /> }
    });
    (root, handle)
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

/// Clicks the first element under `root` that `selector` matches, once there is one.
async fn click(root: &Element, selector: &str) {
    find(root, selector)
        .await
        .unchecked_into::<HtmlElement>()
        .click();
}

/// Signs in to the daemon on the welcome page, as a person pasting its address.
async fn sign_in(root: &Element, daemon: &Daemon) {
    type_into(&find(root, "textarea#paste").await, daemon.tunnel);
    type_into(&find(root, "input#fingerprint").await, daemon.fingerprint);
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

    // Providers lists the machine's accounts by provider.
    click(&root, "button[data-action=providers]").await;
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

    // Removed from its page, it leaves the list.
    click(&root, "button[data-action=remove-account]").await;
    click(&root, "button[data-action=confirm-remove]").await;
    find(&root, ".providers").await;
    let started = js_sys::Date::now();
    while root
        .text_content()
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
