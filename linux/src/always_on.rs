//! Which of a hub's machines are marked 24/7, as the Mac app's `AlwaysOnSection`
//! (`docs/specs/personal-agent.md`, Decided in P39.14): where the hub runs personal agents and
//! scheduled jobs. A machine tells only its owners how it takes hub work (`get_hub_work`), so
//! this asks each machine of the hub that this device owns and is connected to; the others go
//! unsaid. Shown on the Personal agent and Scheduled jobs pages, each marked machine opening
//! its page.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{CommandBody, CommandResult, HostId, Role};

use crate::design::Tone;
use crate::session_view::Sender;

/// Opens a machine's page.
pub type OpenMachine = Rc<dyn Fn(&HostId)>;

pub const TITLE: &str = "24/7 machines";
pub const MEMBERS_ONLY: &str = "Only a machine’s owners see whether it is marked 24/7.";
pub const NONE_MARKED: &str =
    "No machine of yours is marked 24/7. Mark one in Hub work, on its page.";

/// A machine of the hub this device can ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Askable {
    pub host_id: HostId,
    pub name: String,
    /// Whether the hub has it connected.
    pub online: bool,
}

/// The machines of `hub` this device can ask: its own, connected, that the hub lists.
pub fn askable(hub: &Machine, machines: &[Machine]) -> Vec<Askable> {
    machines
        .iter()
        .filter(|m| {
            m.role == Some(Role::Owner)
                && m.connection == ConnectionState::Connected
                && m.hosts.is_empty()
        })
        .filter_map(|m| {
            let listed = hub.hosts.iter().find(|h| h.host_id == m.host_id)?;
            Some(Askable {
                host_id: m.host_id.clone(),
                name: m.name.clone(),
                online: listed.online,
            })
        })
        .collect()
}

/// A hub's 24/7 machines as a group of its own, which asks them and draws itself again when
/// they answer. Cheap to clone.
// screen: always-on-machines
#[derive(Clone)]
pub struct AlwaysOn {
    root: gtk::Box,
    caption: String,
    sender: Sender,
    open: Option<OpenMachine>,
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    machines: Vec<Askable>,
    /// Whether each machine asked is marked; `None` until every one answered once.
    marked: Option<HashMap<HostId, bool>>,
}

impl AlwaysOn {
    pub fn new(caption: &str, sender: Sender, open: Option<OpenMachine>) -> Self {
        Self {
            root: gtk::Box::new(gtk::Orientation::Vertical, 0),
            caption: caption.to_owned(),
            sender,
            open,
            state: Rc::default(),
        }
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Asks each machine of `hub` this device can ask among `machines` again, and draws.
    pub fn ask(&self, hub: &Machine, machines: &[Machine]) {
        let asked = askable(hub, machines);
        self.state.borrow_mut().machines = asked.clone();
        self.draw();
        let this = self.clone();
        let replies: Vec<(HostId, crate::session_view::Reply)> = asked
            .iter()
            .map(|m| {
                (
                    m.host_id.clone(),
                    (self.sender)(m.host_id.clone(), CommandBody::GetHubWork),
                )
            })
            .collect();
        glib::spawn_future_local(async move {
            let mut marked = HashMap::new();
            for (host_id, reply) in replies {
                if let Ok(CommandResult::HubWork { settings }) = reply.await {
                    marked.insert(host_id, settings.always_on);
                }
            }
            this.state.borrow_mut().marked = Some(marked);
            this.draw();
        });
    }

    /// The machines marked, as last answered.
    pub fn marked(&self) -> Vec<Askable> {
        let state = self.state.borrow();
        let Some(marked) = &state.marked else {
            return Vec::new();
        };
        state
            .machines
            .iter()
            .filter(|m| marked.get(&m.host_id) == Some(&true))
            .cloned()
            .collect()
    }

    fn draw(&self) {
        while let Some(child) = self.root.first_child() {
            self.root.remove(&child);
        }
        let group = crate::design::group(TITLE, None);
        group.set_description(Some(&self.caption));
        let (none, asked) = {
            let state = self.state.borrow();
            (state.machines.is_empty(), state.marked.is_some())
        };
        let marked = self.marked();
        let empty = if none {
            Some(MEMBERS_ONLY)
        } else if !asked {
            None
        } else if marked.is_empty() {
            Some(NONE_MARKED)
        } else {
            None
        };
        if let Some(text) = empty {
            group.add(&adw::ActionRow::builder().title(text).build());
        } else if !asked {
            let row = adw::ActionRow::builder()
                .title("Asking your machines…")
                .build();
            row.add_suffix(&gtk::Spinner::builder().spinning(true).build());
            group.add(&row);
        }
        for machine in marked {
            let row = crate::design::status_row(
                &machine.name,
                if machine.online { "Online" } else { "Offline" },
                Some(if machine.online {
                    Tone::Success
                } else {
                    Tone::Neutral
                }),
                None,
                &[],
                self.open.is_some(),
            );
            if let Some(open) = self.open.clone() {
                let host_id = machine.host_id.clone();
                row.connect_activated(move |_| open(&host_id));
            }
            group.add(&row);
        }
        self.root.append(&group);
    }
}
