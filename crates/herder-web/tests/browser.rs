//! The web app in a headless browser, against a real daemon with the fake adapter: a person
//! pastes the daemon's address and fingerprint on the welcome page, signs in with their
//! passkey, and sees the machine and its session in the window; opened again, the app shows
//! them without signing in.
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
use web_sys::{Element, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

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
    type_into(&find(&root, "textarea#paste").await, daemon.tunnel);
    type_into(&find(&root, "input#fingerprint").await, daemon.fingerprint);
    find(&root, "button[data-action=passkey]")
        .await
        .unchecked_into::<HtmlElement>()
        .click();

    // The window lists the machine in the sidebar, and its session under it.
    let row = find(&root, "nav.sidebar .machines button[data-host]").await;
    assert_eq!(row.text_content().unwrap().trim(), "browser-test");
    let session = format!("section.machine [data-session=\"{}\"]", daemon.session);
    find(&root, &session).await;
    find(&root, "section.machine .reach.online").await;
    drop(handle);
    root.remove();

    // Opened again, the browser's profile has the machine: no sign-in.
    let (root, handle) = mount(&profile, passkeys(daemon.passkey));
    find(&root, &session).await;
    assert!(root.query_selector("textarea#paste").unwrap().is_none());
    drop(handle);
    root.remove();
}
