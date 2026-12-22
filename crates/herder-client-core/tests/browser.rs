//! The client in a headless browser, on wasm32, against a real daemon with the fake adapter:
//! signed in through the daemon's tunnel listener by the browser's WebSocket, with the pinned
//! mutual TLS inside, it lists the daemon's sessions; a client opened again in the same browser
//! finds the machine in IndexedDB and connects without signing in.
//!
//! The daemon is `examples/browser_daemon.rs`, which a browser cannot start: run it first and
//! build this test with the `HERDER_BROWSER_*` lines it prints in the environment, as `ci`
//! does. Built without them, the test passes without connecting anywhere.

#![cfg(target_arch = "wasm32")]

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::future::{Either, select};
use herder_client_core::{Client, ConnectionState, Machine};
use herder_protocol::{
    AssertionResponse, PASSKEY_RP_ID, PasskeyAssertion, PasskeyChallenge, SessionId, SignIn,
};
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
use wasm_bindgen_test::{wasm_bindgen_test, wasm_bindgen_test_configure};

wasm_bindgen_test_configure!(run_in_browser);

const TIMEOUT: Duration = Duration::from_secs(20);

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

/// `future`'s output, failing the test after [`TIMEOUT`].
async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    let timer = gloo_timers::future::sleep(TIMEOUT);
    match select(Box::pin(future), Box::pin(timer)).await {
        Either::Left((output, _)) => output,
        Either::Right(_) => panic!("{what} took longer than {TIMEOUT:?}"),
    }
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

/// Waits until the client lists a connected machine.
async fn connected(client: &Client) -> Machine {
    let changes = client.changes();
    within("connecting", async {
        loop {
            if let Some(machine) = client
                .machines()
                .into_iter()
                .find(|machine| machine.connection == ConnectionState::Connected)
            {
                return machine;
            }
            assert!(changes.next().await, "the client stopped");
        }
    })
    .await
}

#[wasm_bindgen_test]
async fn a_browser_signs_in_through_the_tunnel_and_lists_sessions() {
    let Some(daemon) = daemon() else {
        wasm_bindgen_test::console_log!("no daemon given: run examples/browser_daemon first");
        return;
    };
    // A database of its own, so a run never finds an earlier one's machine.
    let profile = format!("herder-browser-test-{}", js_sys::Date::now());

    let client = Client::open(profile.clone(), "herder-browser-test/0".into()).unwrap();
    assert!(client.machines().is_empty());
    let pending = within(
        "reaching the daemon",
        client.sign_in(
            vec![daemon.tunnel.to_owned()],
            daemon.fingerprint.to_owned(),
            Vec::new(),
        ),
    )
    .await
    .unwrap();
    let assertion = assert(daemon.passkey, &pending.challenge());
    let machine = within("signing in", pending.finish(SignIn::Passkey { assertion }))
        .await
        .unwrap();
    assert_eq!(machine.addresses, [daemon.tunnel]);
    within("syncing", client.synced(machine.host_id.clone()))
        .await
        .unwrap();
    let listed = client.machines().remove(0);
    assert_eq!(listed.connection, ConnectionState::Connected);
    assert_eq!(listed.role, Some(herder_protocol::Role::Owner));
    let session = SessionId::new(daemon.session);
    assert!(
        listed
            .sessions
            .iter()
            .any(|head| head.session_id == session),
        "{session} is not among {:?}",
        listed.sessions
    );
    drop(client);

    // The machine and this browser's device key for it are kept in IndexedDB.
    let again = Client::open(profile, "herder-browser-test/0".into()).unwrap();
    let machine = connected(&again).await;
    assert_eq!(machine.host_id, listed.host_id);
    within("syncing again", again.synced(machine.host_id.clone()))
        .await
        .unwrap();
    assert!(
        again.machines()[0]
            .sessions
            .iter()
            .any(|head| head.session_id == session)
    );
}
