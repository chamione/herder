//! A bot's details, as the Mac app's and the Linux app's (`linux/src/bots.rs`): a person's
//! switches, the bot's instructions and memory, and the bots' conversations. What they show
//! and check is here, where unit tests reach it; `bots_view` draws it.

use herder_client_core::Machine;
use herder_protocol::{
    BotFact, BotId, BotKind, BotPlace, BotUser, HostId, MAX_BOT_INSTRUCTIONS_BYTES, SessionOrigin,
    SessionStatus, Timestamp,
};

use crate::fleet::{self, SessionRow};

/// What clearing a bot's memory loses for good.
pub const CLEARING_LOSS: &str =
    "herder keeps no copy. The bot knows these facts again only if someone tells it.";

/// What a bot remembers, as last asked: `None` while asking.
pub type Facts = Option<Result<Vec<BotFact>, String>>;

/// Where its person wrote to the bot: "DM", or the channel, "#general" on Slack.
pub fn place_label(kind: BotKind, place: &BotPlace) -> String {
    match place {
        BotPlace::Direct => "DM".to_owned(),
        BotPlace::Channel { name } if kind == BotKind::Slack => format!("#{name}"),
        BotPlace::Channel { name } => name.clone(),
        BotPlace::Unknown => String::new(),
    }
}

/// What a bot's conversation says before what it is doing: who wrote, and where.
pub fn origin_line(origin: &SessionOrigin) -> String {
    [origin.by.clone(), place_label(origin.kind, &origin.place)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The instructions' first line, or "None", for the bot page's Instructions row.
pub fn instructions_summary(instructions: Option<&str>) -> String {
    instructions
        .and_then(|text| text.lines().find(|line| !line.trim().is_empty()))
        .map_or_else(|| "None".to_owned(), |line| line.trim().to_owned())
}

/// "3 facts", for the bot page's Memory row; empty while it is asked.
pub fn memory_summary(facts: &Facts) -> String {
    match facts {
        None => String::new(),
        Some(Err(_)) => "Unavailable".to_owned(),
        Some(Ok(facts)) => match facts.len() {
            0 => "Nothing yet".to_owned(),
            1 => "1 fact".to_owned(),
            n => format!("{n} facts"),
        },
    }
}

/// How long ago `at` was, in words: "just now", "14 min. ago", "3 days ago".
fn ago(at: Timestamp, now: Timestamp) -> String {
    let seconds = now.as_second().saturating_sub(at.as_second()).max(0);
    match seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min. ago", seconds / 60),
        3600..86_400 => format!("{} hr. ago", seconds / 3600),
        86_400..172_800 => "yesterday".to_owned(),
        172_800..604_800 => format!("{} days ago", seconds / 86_400),
        604_800..1_209_600 => "last wk.".to_owned(),
        _ => format!("{} wk. ago", seconds / 604_800),
    }
}

/// Where and when a fact was learned: "Learned from Ada in #general, 3 days ago".
pub fn learned(fact: &BotFact, now: Timestamp) -> String {
    let place = match &fact.place {
        Some(BotPlace::Channel { name }) => format!("in #{name}"),
        Some(BotPlace::Direct) => "in a direct message".to_owned(),
        None | Some(BotPlace::Unknown) => String::new(),
    };
    let what = if fact.thread.is_none() && fact.by.is_none() {
        "Added by an owner".to_owned()
    } else {
        let mut parts = vec!["Learned".to_owned()];
        if let Some(by) = &fact.by {
            parts.push(format!("from {by}"));
        }
        if !place.is_empty() {
            parts.push(place);
        }
        parts.join(" ")
    };
    format!("{what}, {}", ago(fact.learned_at, now))
}

/// What is wrong with instructions, if anything: that they are over the limit.
pub fn instructions_problem(text: &str) -> Option<String> {
    let bytes = text.len();
    (bytes > MAX_BOT_INSTRUCTIONS_BYTES).then(|| {
        format!(
            "{} bytes over the {} KB limit.",
            bytes - MAX_BOT_INSTRUCTIONS_BYTES,
            MAX_BOT_INSTRUCTIONS_BYTES / 1024
        )
    })
}

/// A fact as a confirmation names it: its first 60 characters, quoted.
pub fn fact_identity(text: &str) -> String {
    let short = if text.chars().count() > 60 {
        format!("{}…", text.chars().take(60).collect::<String>().trim_end())
    } else {
        text.to_owned()
    };
    format!("“{short}”")
}

/// What clearing `count` facts takes.
pub fn clearing(count: usize) -> String {
    if count == 1 {
        "The 1 fact it remembers. Its instructions stay.".to_owned()
    } else {
        format!("All {count} facts it remembers. Its instructions stay.")
    }
}

/// One of a person's five switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Dm,
    Channels,
    Approve,
    Notify,
    Owner,
}

impl Switch {
    pub const ALL: [Switch; 5] = [
        Self::Dm,
        Self::Channels,
        Self::Approve,
        Self::Notify,
        Self::Owner,
    ];

    /// Its title on the person's sheet, and what it means there for `person` on `bot`.
    pub fn text(self, person: &str, bot: &str) -> (&'static str, String) {
        match self {
            Self::Dm => (
                "Message the bot directly",
                format!("{person}’s DMs to {bot} start sessions"),
            ),
            Self::Channels => (
                "Mention it in channels",
                format!("@{bot} in a channel starts a thread"),
            ),
            Self::Approve => (
                "Approve requests",
                "May press Allow when an agent asks".to_owned(),
            ),
            Self::Notify => (
                "Get notified",
                "A DM when a session waits for them or fails".to_owned(),
            ),
            Self::Owner => (
                "Manage the bot",
                format!("May bind channels to projects and change {bot}’s memory from chat"),
            ),
        }
    }

    /// Its name, for tests and the stylesheet.
    pub fn key(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Channels => "channels",
            Self::Approve => "approve",
            Self::Notify => "notify",
            Self::Owner => "owner",
        }
    }

    pub fn of(self, user: &mut BotUser) -> &mut bool {
        match self {
            Self::Dm => &mut user.dm,
            Self::Channels => &mut user.channels,
            Self::Approve => &mut user.approve,
            Self::Notify => &mut user.notify,
            Self::Owner => &mut user.owner,
        }
    }
}

/// A bot's conversations: the bot, by its host, and its sessions, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotGroup {
    pub host_id: HostId,
    pub bot_id: BotId,
    pub kind: BotKind,
    /// The live ones, newest first, each with who wrote and where.
    pub live: Vec<(SessionRow, String)>,
    pub archived: Vec<(SessionRow, String)>,
}

/// The bots' top-level conversations across `machines`, one group per bot, by its id and
/// host. Each session is listed once: from its own machine when this browser is signed in
/// there, else from the hub it is seen through.
pub fn bot_groups(machines: &[Machine]) -> Vec<BotGroup> {
    let signed_in: Vec<&HostId> = machines.iter().map(|m| &m.host_id).collect();
    let mut groups: Vec<BotGroup> = Vec::new();
    for machine in machines {
        for head in &machine.sessions {
            let (Some(origin), None) = (&head.origin, &head.parent) else {
                continue;
            };
            let host = head.host_id.clone().unwrap_or(machine.host_id.clone());
            // A hub's copy of a session of a machine this browser is signed in to.
            if host != machine.host_id && signed_in.contains(&&host) {
                continue;
            }
            if head.status == SessionStatus::Moved {
                continue;
            }
            let row = fleet::row(head, machine);
            let at = match groups
                .iter()
                .position(|g| g.host_id == host && g.bot_id == origin.bot_id)
            {
                Some(at) => at,
                None => {
                    groups.push(BotGroup {
                        host_id: host.clone(),
                        bot_id: origin.bot_id.clone(),
                        kind: origin.kind,
                        live: Vec::new(),
                        archived: Vec::new(),
                    });
                    groups.len() - 1
                }
            };
            let entry = (row, origin_line(origin));
            if head.status == SessionStatus::Archived {
                groups[at].archived.push(entry);
            } else {
                groups[at].live.push(entry);
            }
        }
    }
    for group in &mut groups {
        // Session ids are ULIDs: newest sorts last.
        group.live.sort_by(|a, b| b.0.id.cmp(&a.0.id));
        group.archived.sort_by(|a, b| b.0.id.cmp(&a.0.id));
    }
    groups.sort_by(|a, b| (&a.bot_id, &a.host_id).cmp(&(&b.bot_id, &b.host_id)));
    groups
}

#[cfg(test)]
mod tests {
    use herder_protocol::{FactId, ThreadLink};

    use super::*;

    fn fact(by: Option<&str>, place: Option<BotPlace>) -> BotFact {
        BotFact {
            id: FactId::new("f1"),
            text: "Ada leads payments".to_owned(),
            learned_at: Timestamp::from_second(1_000_000).expect("a time"),
            thread: by.map(|_| ThreadLink {
                kind: BotKind::Slack,
                bot_id: BotId::new("trash-can"),
                channel_id: "C1".to_owned(),
                thread_id: "1.2".to_owned(),
                url: None,
            }),
            place,
            by: by.map(str::to_owned),
        }
    }

    #[test]
    fn a_fact_says_where_and_when_it_was_learned() {
        let now = Timestamp::from_second(1_000_000 + 3 * 86_400).expect("a time");
        let channel = Some(BotPlace::Channel {
            name: "general".to_owned(),
        });
        assert_eq!(
            learned(&fact(Some("Ada"), channel), now),
            "Learned from Ada in #general, 3 days ago"
        );
        assert_eq!(
            learned(&fact(None, None), now),
            "Added by an owner, 3 days ago"
        );
    }

    #[test]
    fn the_knowledge_rows_say_what_each_holds() {
        assert_eq!(instructions_summary(None), "None");
        assert_eq!(
            instructions_summary(Some("\n  Be brief.\nAlways.")),
            "Be brief."
        );
        assert_eq!(memory_summary(&None), "");
        assert_eq!(memory_summary(&Some(Ok(vec![]))), "Nothing yet");
        assert_eq!(memory_summary(&Some(Ok(vec![fact(None, None)]))), "1 fact");
        assert!(
            instructions_problem(&"x".repeat(MAX_BOT_INSTRUCTIONS_BYTES + 3))
                .is_some_and(|why| why.starts_with("3 bytes over"))
        );
        assert_eq!(instructions_problem("short"), None);
        assert_eq!(
            fact_identity(&"a".repeat(70)),
            format!("“{}…”", "a".repeat(60))
        );
    }

    #[test]
    fn a_bot_conversation_says_who_wrote_and_where() {
        let origin = SessionOrigin {
            bot_id: BotId::new("trash-can"),
            kind: BotKind::Slack,
            by: "Ada".to_owned(),
            place: BotPlace::Channel {
                name: "ops".to_owned(),
            },
        };
        assert_eq!(origin_line(&origin), "Ada · #ops");
        let dm = SessionOrigin {
            place: BotPlace::Direct,
            ..origin
        };
        assert_eq!(origin_line(&dm), "Ada · DM");
    }

    #[test]
    fn a_switch_changes_its_own_flag() {
        let mut user = BotUser {
            external_user_id: "U1".to_owned(),
            display_name: "Sam".to_owned(),
            dm: false,
            channels: false,
            approve: false,
            notify: false,
            owner: false,
            user_id: None,
        };
        for switch in Switch::ALL {
            *switch.of(&mut user) = true;
        }
        assert!(user.dm && user.channels && user.approve && user.notify && user.owner);
        assert_eq!(
            Switch::Channels.text("Sam", "bot").1,
            "@bot in a channel starts a thread"
        );
    }

    #[test]
    fn the_bots_conversations_group_by_bot_newest_first() {
        let machine: Machine = serde_json::from_value(serde_json::json!({
            "host_id": "studio", "name": "studio", "addresses": [], "address": null,
            "fingerprint": "ab", "connection": "Connected",
            "quality": herder_client_core::ConnectionQuality::default(),
            "role": "owner", "user_id": null, "person_id": null, "herder_version": null,
            "sessions": [
                session("01A", "trash-can", "idle"),
                session("01C", "trash-can", "running"),
                session("01B", "acme", "archived"),
                {"session_id": "01D", "head_seq": 1, "status": "idle", "account_id": "a",
                 "children_need_you": 0, "title": "No bot"},
            ],
            "hosts": [], "projects": [], "accounts": [], "failover": {"pin": false},
            "providers": [], "terminals": [], "resources": null, "session_usage": {},
            "hub": null, "skills": null, "session_skills": {}, "update": null, "approvals": [],
        }))
        .expect("a machine");
        let groups = bot_groups(&[machine]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].bot_id, BotId::new("acme"));
        assert_eq!(groups[0].archived.len(), 1);
        let live: Vec<&str> = groups[1].live.iter().map(|(r, _)| r.id.as_str()).collect();
        assert_eq!(live, ["01C", "01A"]);
        assert_eq!(groups[1].live[0].1, "Ada · DM");
    }

    fn session(id: &str, bot: &str, status: &str) -> serde_json::Value {
        serde_json::json!({
            "session_id": id,
            "head_seq": 1,
            "status": status,
            "account_id": "a",
            "children_need_you": 0,
            "title": format!("Task {id}"),
            "origin": {"bot_id": bot, "kind": "slack", "by": "Ada", "place": {"type": "direct"}},
        })
    }
}
