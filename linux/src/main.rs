//! The GTK4 desktop app: paired machines and their sessions, over
//! [`herder_client_core::Client`] like the TUI.
//!
//! - `app`: the tokio runtime the client runs on, the application, and the wiring between
//!   the client and the window.
//! - `lists`: the session lists, built from plain [`herder_client_core::Machine`] values and
//!   what each session's subscription said.
//! - `session`: one session's transcript and state, folded from its subscription.
//! - `window`: the main window, as the Mac app's: the sidebar, the lists and the session.
//! - `hub`: Hub: the hubs, their machines and their remote access.
//! - `integrations`: Integrations: the machines' bots, their pages, and the catalog.
//! - `machines`: a machine's page, and adding a machine.
//! - `add_device`: Add › A device of yours, its `herder://fleet` QR code and link.
//! - `new_session`: the New Session picker.
//! - `draft`: a new session's empty chat.
//! - `folders`: the folder browser.
//! - `prs`: pull requests, in the session view and in the window's list of all of them.
//! - `session_view`, `transcript`, `tools`, `markdown`: the open session, its transcript and
//!   composer.
//! - `images`: images attached to prompts, their thumbnails and the full-size viewer.
//! - `artifacts`, `agents`: what agents published, and the sub-agents they ran.
//! - `shortcuts`: the keyboard shortcuts, their cheat sheet and Settings → Shortcuts.
//! - `skills`: Skills: the library, the accounts' and the projects' skills, and their sheets.
//! - `project_settings`: a project's settings.
//! - `theme`: the colour tokens and the rules that use them.
//! - `design`: the design system's components and their gallery (`--design-gallery`).
//!
//! GTK and libadwaita are Linux's, so on any other OS the binary only says where it runs and
//! the workspace still builds there.

#[cfg(target_os = "linux")]
mod add_device;
#[cfg(target_os = "linux")]
mod agents;
#[cfg(target_os = "linux")]
mod always_on;
#[cfg(target_os = "linux")]
mod app;
#[cfg(target_os = "linux")]
mod artifacts;
#[cfg(target_os = "linux")]
mod bots;
#[cfg(target_os = "linux")]
mod checkpoints;
#[cfg(target_os = "linux")]
mod children;
#[cfg(target_os = "linux")]
mod design;
#[cfg(target_os = "linux")]
mod destructive;
#[cfg(target_os = "linux")]
mod directory;
#[cfg(target_os = "linux")]
mod draft;
#[cfg(all(test, target_os = "linux"))]
mod e2e;
#[cfg(target_os = "linux")]
mod failures;
#[cfg(target_os = "linux")]
mod find;
#[cfg(target_os = "linux")]
mod folders;
#[cfg(target_os = "linux")]
mod hub;
#[cfg(target_os = "linux")]
mod hub_page;
#[cfg(target_os = "linux")]
mod images;
#[cfg(target_os = "linux")]
mod inspector;
#[cfg(target_os = "linux")]
mod integrations;
#[cfg(target_os = "linux")]
mod jobs;
#[cfg(target_os = "linux")]
mod lists;
#[cfg(target_os = "linux")]
mod machine_page;
#[cfg(target_os = "linux")]
mod machines;
#[cfg(target_os = "linux")]
mod markdown;
#[cfg(target_os = "linux")]
mod mcp;
#[cfg(target_os = "linux")]
mod name_label;
#[cfg(target_os = "linux")]
mod needs_you;
#[cfg(target_os = "linux")]
mod new_session;
#[cfg(target_os = "linux")]
mod passage_comment;
#[cfg(target_os = "linux")]
mod personal_agent;
#[cfg(target_os = "linux")]
mod project_settings;
#[cfg(target_os = "linux")]
mod provider_logos;
#[cfg(target_os = "linux")]
mod provider_versions;
#[cfg(target_os = "linux")]
mod prs;
#[cfg(target_os = "linux")]
mod queue;
#[cfg(target_os = "linux")]
mod release;
#[cfg(target_os = "linux")]
mod remote;
#[cfg(target_os = "linux")]
mod remote_page;
#[cfg(all(test, target_os = "linux"))]
mod screenshots;
#[cfg(target_os = "linux")]
mod secrets;
#[cfg(target_os = "linux")]
mod session;
#[cfg(target_os = "linux")]
mod session_view;
#[cfg(target_os = "linux")]
mod shortcuts;
#[cfg(target_os = "linux")]
mod skill_picker;
#[cfg(target_os = "linux")]
mod skills;
#[cfg(target_os = "linux")]
mod splash;
#[cfg(target_os = "linux")]
mod tasks;
#[cfg(target_os = "linux")]
mod theme;
#[cfg(target_os = "linux")]
mod tools;
#[cfg(target_os = "linux")]
mod trackers;
#[cfg(target_os = "linux")]
mod transcript;
#[cfg(all(test, target_os = "linux"))]
mod view_tests;
#[cfg(target_os = "linux")]
mod web_artifacts;
#[cfg(target_os = "linux")]
mod window;

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    app::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("herder's desktop app runs on Linux; on a Mac, use the herder app for macOS");
    std::process::exit(1);
}
