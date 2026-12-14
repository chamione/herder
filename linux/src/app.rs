//! The tokio runtime the client runs on, the application, and the wiring between the client
//! and the window. `herder-gtk --demo` opens the demo fleet the Mac app offers, recorded by
//! `apple/scripts/record-demo.sh`, with no profile and no connection.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use herder_client_core::{
    Client, Demo, Error, FleetLink, FleetMachine, Machine, RouteChoice, WireGuardTunnel,
};
use herder_protocol::{ErrorCode, HostId, Provider};

use crate::lists::{self, SessionKey};
use crate::machines::{self, MachineOps};
use crate::theme;
use crate::window::MainWindow;

const APP_ID: &str = "sh.herder.Herder";

/// The demo fleet, as the Mac app bundles it.
const DEMO: &str = include_str!("../../apple/HerderKit/Sources/HerderKit/Resources/demo.json");

pub fn main() -> glib::ExitCode {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("herder: starting the tokio runtime: {err}");
            return glib::ExitCode::FAILURE;
        }
    };
    // The client spawns its connections on the runtime, and the GTK callbacks that open it
    // run on this thread.
    let _runtime = runtime.enter();
    let mut args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--design-gallery") {
        args.retain(|arg| arg != "--design-gallery");
        let app = adw::Application::builder()
            .application_id("sh.herder.Herder.Gallery")
            .build();
        app.connect_activate(|app| {
            theme::load();
            crate::design::gallery_window(app).present();
        });
        return app.run_with_args(&args);
    }
    let demo = args.iter().any(|arg| arg == "--demo");
    args.retain(|arg| arg != "--demo");
    let app = adw::Application::builder()
        .application_id(if demo {
            "sh.herder.Herder.Demo"
        } else {
            APP_ID
        })
        .build();
    // herder:// links open here: a fleet or login link signs this device in.
    app.set_flags(gio::ApplicationFlags::HANDLES_OPEN);
    let opened: Rc<std::cell::RefCell<Option<MainWindow>>> = Rc::default();
    let shown = Rc::clone(&opened);
    app.connect_activate(move |app| {
        activate(app, demo, &shown);
    });
    app.connect_open(move |app, files, _| {
        let window = activate(app, demo, &opened);
        if let Some(link) = files.first() {
            window.open_link(&link.uri());
        }
    });
    app.run_with_args(&args)
}

/// Presents the window, opening it and its client the first time.
fn activate(
    app: &adw::Application,
    demo: bool,
    opened: &Rc<std::cell::RefCell<Option<MainWindow>>>,
) -> MainWindow {
    if let Some(window) = opened.borrow().as_ref() {
        window.present();
        return window.clone();
    }
    theme::load();
    let window = MainWindow::new(Some(app));
    if demo {
        window.set_demo();
    } else {
        window.watch_releases();
    }
    window.show_splash();
    let client = if demo { open_demo() } else { open_client() };
    match client {
        Ok(client) => connect(app, &window, client),
        Err(err) => {
            window.show_error(&err);
            window.hide_splash();
        }
    }
    window.present();
    *opened.borrow_mut() = Some(window.clone());
    window
}

/// Opens the demo fleet: its machines show as connected, and nothing is sent.
pub(crate) fn open_demo() -> Result<Client, String> {
    let demo: Demo =
        serde_json::from_str(DEMO).map_err(|err| format!("the demo is not one: {err}"))?;
    Ok(Client::open_demo(demo))
}

/// Opens this device's profile, the one the TUI uses.
fn open_client() -> Result<Client, String> {
    let config_dir = profile_dir(|var| std::env::var_os(var), glib::user_config_dir);
    let config_dir = config_dir
        .to_str()
        .ok_or_else(|| format!("the config dir {} is not valid UTF-8", config_dir.display()))?
        .to_owned();
    Client::open(
        config_dir,
        format!("herder-gtk/{}", env!("CARGO_PKG_VERSION")),
    )
    .map_err(describe)
}

/// The profile's directory, the TUI's: `$XDG_CONFIG_HOME/herder`. In the Flatpak,
/// `XDG_CONFIG_HOME` is the app's own directory under `~/.var/app`, so it takes the host's,
/// `HOST_XDG_CONFIG_HOME` or else `~/.config`, whose `herder` directory the sandbox may open.
fn profile_dir(
    env: impl Fn(&str) -> Option<OsString>,
    user_config_dir: impl FnOnce() -> PathBuf,
) -> PathBuf {
    let absolute = |var| {
        env(var)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let config = if env("FLATPAK_ID").is_some() {
        absolute("HOST_XDG_CONFIG_HOME")
            .or_else(|| absolute("HOME").map(|home| home.join(".config")))
    } else {
        None
    };
    config.unwrap_or_else(user_config_dir).join("herder")
}

/// Shows the client's machines and their sessions as they change, and wires the app actions
/// to it.
fn connect(app: &adw::Application, window: &MainWindow, client: Client) {
    wire(window, &client);
    window.set_ops(Rc::new(Fleet(client.clone())));
    // What Remote access saw working from outside, so at home it still says what worked away.
    window.set_sightings(crate::remote::Sightings::at(
        glib::user_data_dir()
            .join("herder")
            .join("remote-sightings.json"),
    ));

    let reconnect = gio::SimpleAction::new("reconnect", None);
    let woken = client.clone();
    reconnect.connect_activate(move |_, _| woken.wake());
    app.add_action(&reconnect);

    // A desktop app is not backgrounded; quitting is when the offline cache must be saved.
    app.connect_shutdown(move |_| client.suspend());
}

/// Shows the client's machines and their sessions in `window` as they change, and sends the
/// session view's commands through it.
pub(crate) fn wire(window: &MainWindow, client: &Client) {
    let sender = client.clone();
    window.set_sender(Rc::new(move |host_id, command| {
        let client = sender.clone();
        Box::pin(async move { client.send(host_id, command).await.map_err(describe) })
    }));
    let shows = client.clone();
    window.set_show(Rc::new(move |host_id, session_ids| {
        // A machine forgotten meanwhile has nothing to be told.
        let _ = shows.show_sessions(host_id, session_ids);
    }));
    let mut subscriptions = Subscriptions::default();
    let mut refresh = {
        let window = window.clone();
        let client = client.clone();
        move || {
            let machines = client.machines();
            window.show_machines(&machines);
            subscriptions.sync(&client, &window, &machines);
        }
    };
    refresh();
    let changes = client.changes();
    glib::spawn_future_local(async move {
        while changes.next().await {
            refresh();
        }
    });
}

/// One task per listed session, folding its updates into the window.
#[derive(Default)]
struct Subscriptions(HashMap<SessionKey, glib::JoinHandle<()>>);

impl Subscriptions {
    /// Subscribes to every listed session and drops the ones no longer listed.
    fn sync(&mut self, client: &Client, window: &MainWindow, machines: &[Machine]) {
        let listed = lists::keys(machines);
        let tasks = &mut self.0;
        tasks.retain(|key, task| {
            let keep = listed.contains(key);
            if !keep {
                // Dropping the subscription with its task unsubscribes.
                task.abort();
            }
            keep
        });
        for key in listed {
            if tasks.contains_key(&key) {
                continue;
            }
            let Ok(subscription) =
                client.subscribe_session(key.host_id.clone(), key.session_id.clone())
            else {
                // The machine is gone; the next machine list drops the session.
                continue;
            };
            let window = window.clone();
            let task_key = key.clone();
            let task = glib::spawn_future_local(async move {
                while let Some(update) = subscription.next().await {
                    window.apply(&task_key, &update);
                }
            });
            tasks.insert(key, task);
        }
    }
}

/// Hub's and the machines' pages' operations, on the client.
struct Fleet(Client);

impl MachineOps for Fleet {
    fn reconnect(&self, host_id: HostId) {
        let client = self.0.clone();
        glib::spawn_future_local(async move {
            if let Err(err) = client.reconnect(host_id).await {
                glib::g_warning!("herder", "reconnecting: {err}");
            }
        });
    }

    fn rename(&self, host_id: HostId, name: String) -> Result<(), String> {
        self.0.rename(host_id, name).map_err(describe)
    }

    fn forget(&self, host_id: HostId) -> Result<(), String> {
        self.0.forget(host_id).map_err(describe)
    }

    fn log_in(
        &self,
        machine: FleetMachine,
        shown: Box<dyn Fn(String)>,
        done: Box<dyn FnOnce(Result<String, machines::Failed>)>,
    ) {
        let client = self.0.clone();
        let (code_tx, mut code_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        // The sign-in waits on the network and on the approval: on the runtime, with the
        // code and the end handed back to this thread.
        tokio::spawn(async move {
            let result = client
                .log_in(machine, move |code, _| {
                    let _ = code_tx.send(code.to_owned());
                })
                .await
                .map(|machine| machine.name)
                .map_err(|err| match err {
                    Error::Unreachable { .. } => machines::Failed::Unreachable,
                    err => machines::Failed::Other(describe(err)),
                });
            let _ = done_tx.send(result);
        });
        glib::spawn_future_local(async move {
            while let Some(code) = code_rx.recv().await {
                shown(code);
            }
        });
        glib::spawn_future_local(async move {
            done(done_rx.await.unwrap_or_else(|_| {
                Err(machines::Failed::Other("the sign-in stopped".to_owned()))
            }));
        });
    }

    fn share(&self, done: Box<dyn FnOnce(Result<FleetLink, String>)>) {
        let client = self.0.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        // It asks the connected machines for their people and the hub for its pass: on the
        // runtime, with the link handed back to this thread.
        tokio::spawn(async move {
            let _ = done_tx.send(client.share().await.map_err(describe));
        });
        glib::spawn_future_local(async move {
            done(
                done_rx
                    .await
                    .unwrap_or_else(|_| Err("making the link stopped".to_owned())),
            );
        });
    }

    fn install_provider(
        &self,
        host_id: HostId,
        provider: Provider,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        let client = self.0.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            // The installer runs in a terminal on the machine, which keeps going once this
            // stream is dropped; its CLI's new version shows in the machine's providers.
            let result = client
                .install_provider(host_id, provider, 100, 30)
                .await
                .map(drop)
                .map_err(|err| err.to_string());
            let _ = done_tx.send(result);
        });
        glib::spawn_future_local(async move {
            done(
                done_rx
                    .await
                    .unwrap_or_else(|_| Err("it stopped".to_owned())),
            );
        });
    }

    fn set_hub_wireguard(
        &self,
        host_id: HostId,
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        let client = self.0.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        // It generates a key and waits on the hub: on the runtime.
        tokio::spawn(async move {
            let result = client
                .set_hub_wireguard(host_id, enabled)
                .await
                .map_err(describe);
            let _ = done_tx.send(result);
        });
        glib::spawn_future_local(async move {
            done(
                done_rx
                    .await
                    .unwrap_or_else(|_| Err("it stopped".to_owned())),
            );
        });
    }

    fn set_addresses(&self, host_id: HostId, addresses: Vec<String>) -> Result<(), String> {
        self.0.set_addresses(host_id, addresses).map_err(describe)
    }

    fn connect_through(
        &self,
        host_id: HostId,
        address: String,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        let client = self.0.clone();
        let addresses = client
            .machines()
            .into_iter()
            .find(|m| m.host_id == host_id)
            .map(|m| m.addresses)
            .unwrap_or_default();
        let first: Vec<String> = std::iter::once(address.clone())
            .chain(addresses.into_iter().filter(|a| a != &address))
            .collect();
        if let Err(err) = client.set_addresses(host_id.clone(), first) {
            done(Err(describe(err)));
            return;
        }
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        // It waits on the network: on the runtime.
        tokio::spawn(async move {
            let result = client
                .reconnect(host_id)
                .await
                .map_err(describe)
                .and_then(|used| {
                    if used == address {
                        Ok(())
                    } else {
                        Err(format!(
                            "{address} did not answer; connected through {used}."
                        ))
                    }
                });
            let _ = done_tx.send(result);
        });
        glib::spawn_future_local(async move {
            done(
                done_rx
                    .await
                    .unwrap_or_else(|_| Err("it stopped".to_owned())),
            );
        });
    }
    fn set_route(
        &self,
        host_id: HostId,
        address: String,
        choice: RouteChoice,
    ) -> Result<(), String> {
        self.0.set_route(host_id, address, choice).map_err(describe)
    }

    fn wireguard_tunnels(&self) -> Vec<WireGuardTunnel> {
        self.0.wireguard_tunnels().unwrap_or_else(|err| {
            glib::g_warning!("herder", "reading the WireGuard configs: {err}");
            Vec::new()
        })
    }

    fn import_wireguard(&self, name: String, config: String) -> Result<(), String> {
        self.0
            .import_wireguard(name, config)
            .map(|_| ())
            .map_err(describe)
    }

    fn remove_wireguard(&self, id: String) -> Result<(), String> {
        self.0.remove_wireguard(id).map_err(describe)
    }

    fn set_address_headers(
        &self,
        host_id: HostId,
        address: String,
        headers: HashMap<String, String>,
    ) -> Result<(), String> {
        self.0
            .set_address_headers(host_id, address, headers)
            .map_err(describe)
    }

    fn front_door_sign_in(
        &self,
        host_id: HostId,
        address: String,
        open: Box<dyn FnOnce(String)>,
        done: Box<dyn FnOnce(Result<(), String>)>,
    ) {
        let client = self.0.clone();
        let (url_tx, url_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        // It waits on the proxy, then on the person signing in: on the runtime, with the page
        // to open and the end handed back to this thread.
        tokio::spawn(async move {
            let result = match client.begin_front_door_sign_in(host_id, address).await {
                Ok(sign_in) => {
                    let _ = url_tx.send(sign_in.url());
                    sign_in.finish().await
                }
                Err(err) => Err(err),
            };
            let _ = done_tx.send(result.map_err(describe));
        });
        glib::spawn_future_local(async move {
            if let Ok(url) = url_rx.await {
                open(url);
            }
        });
        glib::spawn_future_local(async move {
            done(
                done_rx
                    .await
                    .unwrap_or_else(|_| Err("the sign-in stopped".to_owned())),
            );
        });
    }
}

/// What a refusal says when the machine's herder doesn't know the command.
pub const NEWER_HERDER: &str =
    "The herder on that machine is too old for this. Update it, then try again.";

/// A client error as a sentence for the UI: what failed and what to do next, in the words the
/// Mac and iPhone apps use. The client's own `Display` is terse, for logs.
pub fn describe(err: Error) -> String {
    match err {
        Error::InvalidLink { message }
        | Error::Local { message }
        | Error::SignInRefused { message, .. } => message,
        Error::Unreachable { message } => {
            format!("Could not reach the machine ({message}). Check that it is on and online.")
        }
        Error::UnknownMachine { host_id } => {
            format!("This device is not paired with machine {host_id}. Pair it again.")
        }
        // The machine refused a command it does not know: its herder is older than this app.
        Error::Rejected { info }
            if info.code == ErrorCode::BadRequest && info.message.contains("unknown variant `") =>
        {
            NEWER_HERDER.to_owned()
        }
        Error::Rejected { info } => info.message,
        Error::Closed => {
            "The app closed its connection before this finished. Try again.".to_owned()
        }
        Error::Demo => "This is the demo, so nothing was sent.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |var| {
            vars.iter()
                .find(|(name, _)| *name == var)
                .map(|(_, value)| OsString::from(value))
        }
    }

    fn glib_dir() -> PathBuf {
        PathBuf::from("/home/u/.config")
    }

    #[test]
    fn the_profile_is_in_the_user_config_dir_outside_the_flatpak() {
        let vars = [("HOME", "/home/u"), ("HOST_XDG_CONFIG_HOME", "/elsewhere")];
        assert_eq!(
            profile_dir(env(&vars), glib_dir),
            PathBuf::from("/home/u/.config/herder")
        );
    }

    #[test]
    fn the_flatpak_opens_the_hosts_profile() {
        let sandbox = || PathBuf::from("/home/u/.var/app/sh.herder.Herder/config");
        let vars = [("FLATPAK_ID", "sh.herder.Herder"), ("HOME", "/home/u")];
        assert_eq!(
            profile_dir(env(&vars), sandbox),
            PathBuf::from("/home/u/.config/herder")
        );
        let vars = [
            ("FLATPAK_ID", "sh.herder.Herder"),
            ("HOME", "/home/u"),
            ("HOST_XDG_CONFIG_HOME", "/home/u/conf"),
        ];
        assert_eq!(
            profile_dir(env(&vars), sandbox),
            PathBuf::from("/home/u/conf/herder")
        );
    }

    #[test]
    fn an_error_says_what_failed_and_what_to_do_next() {
        assert_eq!(
            describe(Error::Unreachable {
                message: "timed out".into()
            }),
            "Could not reach the machine (timed out). Check that it is on and online."
        );
        let unknown = herder_protocol::ErrorInfo {
            code: ErrorCode::BadRequest,
            message: "unknown variant `hub_status`, expected one of `send`".into(),
        };
        assert_eq!(
            describe(Error::Rejected { info: unknown }),
            "The herder on that machine is too old for this. Update it, then try again."
        );
        let refused = herder_protocol::ErrorInfo {
            code: ErrorCode::Forbidden,
            message: "owners only".into(),
        };
        assert_eq!(describe(Error::Rejected { info: refused }), "owners only");
        assert_eq!(
            describe(Error::Demo),
            "This is the demo, so nothing was sent."
        );
    }
}
