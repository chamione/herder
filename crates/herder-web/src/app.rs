//! The app: the client, the passkeys it signs in with, and the machines as the client last
//! listed them, which every screen reads.

use std::sync::Arc;

use herder_client_core::{Client, Demo, Machine};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::passkey::Passkeys;
use crate::providers_view::Runs;
use crate::shell::Shell;
use crate::splash::Splash;
use crate::welcome::Welcome;

/// The demo fleet the apps offer, as recorded for them (scripts/record-demo.sh).
const DEMO: &str = include_str!("../../../apple/HerderKit/Sources/HerderKit/Resources/demo.json");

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
    /// The logins and installs this browser started, which Activity lists.
    pub runs: Runs,
}

/// Mounts the app on the page, with the browser's profile and passkeys, which also sign
/// what a machine wants a fresh assertion for.
pub fn start() {
    let passkeys = Passkeys::browser();
    let client = Client::open_with_passkey(
        PROFILE.to_owned(),
        // Named, so the person's devices tell this browser from their others.
        format!(
            "{}/{} ({})",
            crate::people::THIS_CLIENT,
            env!("CARGO_PKG_VERSION"),
            crate::fleet_people::this_browser()
        ),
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

/// What every screen works with, over `client`, its machines following the client's.
fn ctx(client: Client, passkeys: Passkeys) -> Ctx {
    let machines = RwSignal::new(client.machines());
    let watched = client.clone();
    spawn_local(async move {
        let changes = watched.changes();
        // Until the screens that read them are gone, as the demo's are once it is left.
        while changes.next().await {
            if machines.try_set(watched.machines()).is_some() {
                break;
            }
        }
    });
    Ctx {
        runs: Runs::new(client.clone()),
        client,
        passkeys,
        machines,
    }
}

/// The app over `client`, signing in with `passkeys`: the launch splash, then the welcome page
/// until the browser is signed in to a machine, and the window once it is. The welcome page
/// opens the demo, whose window has a band that leaves it.
#[component]
pub fn App(client: Client, passkeys: Passkeys) -> impl IntoView {
    let ctx = ctx(client, passkeys);
    let machines = ctx.machines;
    let signed_in = move || machines.with(|machines| !machines.is_empty());
    let ready = Signal::derive(move || {
        machines.with(|machines| crate::lists::ready(machines, &crate::fleet::places(machines)))
    });
    let demo = RwSignal::new(None::<Client>);
    let explore = Callback::new(move |()| match serde_json::from_str::<Demo>(DEMO) {
        Ok(recorded) => demo.set(Some(Client::open_demo(recorded))),
        Err(err) => leptos::logging::error!("the demo is not one: {err}"),
    });
    let leave = Callback::new(move |()| demo.set(None));
    let welcome = ctx.clone();
    let passkeys = ctx.passkeys.clone();
    // The demo's screens, and what they read, live while it shows.
    let window = move || match demo.get() {
        Some(client) => {
            let demo = self::ctx(client, passkeys.clone());
            view! { <Shell ctx=demo leave_demo=leave /> }.into_any()
        }
        None => {
            let welcome = welcome.clone();
            let ctx = ctx.clone();
            view! {
                <Show when=signed_in fallback=move || view! { <Welcome ctx=welcome.clone() demo=explore /> }>
                    <Shell ctx=ctx.clone() />
                </Show>
            }
            .into_any()
        }
    };
    view! {
        <Splash ready=ready />
        {window}
    }
}
