//! herder in a browser: the web app's UI, in Leptos, over `herder-client-core` running as
//! WASM (docs/specs/web-app.md). The browser is an ordinary herder device: it keeps its device
//! keys in IndexedDB and reaches machines at their `wss://` addresses, or through their hub.
//!
//! [`start`] mounts the app on the page `trunk` builds from `index.html`. The UI exists only
//! on wasm32; natively the crate is what a person pastes ([`paste`]), the fleet's rows and the
//! Board ([`fleet`]), the window's lists ([`lists`]), a machine's page ([`machine`]), the Hub
//! and a hub's page ([`hub`]), its scheduled jobs ([`jobs`]), providers and accounts
//! ([`accounts`]), a
//! session's transcript as folded from its events ([`session`]), the agent's Markdown
//! ([`markdown`]), what starting a session picks ([`starting`]), the terminal emulator
//! ([`term`]), integrations and bots ([`integrations`]), skills ([`skills`]), keyboard
//! shortcuts ([`shortcuts`]) and the fleet's people, devices and passkeys ([`people`]),
//! which unit tests cover.

pub mod accounts;
pub mod activity;
pub mod bots;
pub mod fleet;
pub mod hub;
pub mod integrations;
pub mod jobs;
pub mod lists;
pub mod machine;
pub mod markdown;
pub mod passage;
pub mod paste;
pub mod people;
pub mod project_settings;
pub mod session;
pub mod shortcuts;
pub mod skills;
pub mod starting;
pub mod term;
pub mod transcript;

#[cfg(target_arch = "wasm32")]
mod activity_view;
#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod approve;
#[cfg(target_arch = "wasm32")]
mod artifacts;
#[cfg(target_arch = "wasm32")]
mod board;
#[cfg(target_arch = "wasm32")]
mod bots_view;
#[cfg(target_arch = "wasm32")]
mod composer;
#[cfg(target_arch = "wasm32")]
mod fetch;
#[cfg(target_arch = "wasm32")]
mod fleet_people;
#[cfg(target_arch = "wasm32")]
mod folder_browser;
#[cfg(target_arch = "wasm32")]
mod hub_area;
#[cfg(target_arch = "wasm32")]
mod hub_page_view;
#[cfg(target_arch = "wasm32")]
mod hub_view;
#[cfg(target_arch = "wasm32")]
mod inspector;
#[cfg(target_arch = "wasm32")]
mod integrations_view;
#[cfg(target_arch = "wasm32")]
mod jobs_view;
#[cfg(target_arch = "wasm32")]
mod lists_view;
#[cfg(target_arch = "wasm32")]
mod machine_view;
#[cfg(target_arch = "wasm32")]
mod new_session;
#[cfg(target_arch = "wasm32")]
mod passage_view;
#[cfg(target_arch = "wasm32")]
mod passkey;
#[cfg(target_arch = "wasm32")]
mod people_view;
#[cfg(target_arch = "wasm32")]
mod project_settings_view;
#[cfg(target_arch = "wasm32")]
mod providers_view;
#[cfg(target_arch = "wasm32")]
mod secrets;
#[cfg(target_arch = "wasm32")]
mod session_parts;
#[cfg(target_arch = "wasm32")]
mod session_view;
#[cfg(target_arch = "wasm32")]
mod sheet;
#[cfg(target_arch = "wasm32")]
mod shell;
#[cfg(target_arch = "wasm32")]
mod shortcuts_view;
#[cfg(target_arch = "wasm32")]
mod sign_in;
#[cfg(target_arch = "wasm32")]
mod skill_picker;
#[cfg(target_arch = "wasm32")]
mod skills_view;
#[cfg(target_arch = "wasm32")]
mod splash;
#[cfg(target_arch = "wasm32")]
mod terminal;
#[cfg(target_arch = "wasm32")]
mod welcome;
#[cfg(target_arch = "wasm32")]
mod you;

#[cfg(target_arch = "wasm32")]
pub use app::{App, start};
#[cfg(target_arch = "wasm32")]
pub use passkey::Passkeys;
