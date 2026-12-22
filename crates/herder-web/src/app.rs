//! The app: the client, the passkeys it signs in with, and the machines as the client last
//! listed them, which every screen reads.

use std::sync::Arc;

use herder_client_core::{Client, Machine};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::passkey::Passkeys;
use crate::shell::Shell;
use crate::welcome::Welcome;

/// The IndexedDB database the browser's profile lives in: its machines and device keys.
const PROFILE: &str = "herder";

/// What every screen works with.
#[derive(Clone)]
pub struct Ctx {
    /// The browser's herder client.
    pub client: Client,
    /// How the person signs in.
    pub passkeys: Passkeys,
    /// Every machine this browser is signed in to, as the client last listed them.
    pub machines: RwSignal<Vec<Machine>>,
}

/// Mounts the app on the page, with the browser's profile and passkeys, which also sign
/// what a machine wants a fresh assertion for.
pub fn start() {
    let passkeys = Passkeys::browser();
    let client = Client::open_with_passkey(
        PROFILE.to_owned(),
        format!("herder-web/{}", env!("CARGO_PKG_VERSION")),
        Arc::new(passkeys.clone()),
    );
    match client {
        Ok(client) => leptos::mount::mount_to_body(move || {
            view! { <App client=client passkeys=passkeys /> }
        }),
        Err(err) => leptos::mount::mount_to_body(move || {
            view! {
                <main class="fatal">
                    <h1>"herder cannot start in this browser"</h1>
                    <p>{err.to_string()}</p>
                </main>
            }
        }),
    }
}

/// The app over `client`, signing in with `passkeys`: the welcome page until the browser is
/// signed in to a machine, then the window.
#[component]
pub fn App(client: Client, passkeys: Passkeys) -> impl IntoView {
    let machines = RwSignal::new(client.machines());
    let watched = client.clone();
    spawn_local(async move {
        let changes = watched.changes();
        while changes.next().await {
            machines.set(watched.machines());
        }
    });
    let ctx = Ctx {
        client,
        passkeys,
        machines,
    };
    let signed_in = move || machines.with(|machines| !machines.is_empty());
    let welcome = ctx.clone();
    view! {
        <Show when=signed_in fallback=move || view! { <Welcome ctx=welcome.clone() /> }>
            <Shell ctx=ctx.clone() />
        </Show>
    }
}
