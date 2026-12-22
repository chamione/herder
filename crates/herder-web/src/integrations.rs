//! Integrations and bots, as the Mac app's (`IntegrationsView.swift`) and the Linux app's
//! (`linux/src/integrations.rs`): one row each for Slack and Telegram, whatever number of bots
//! they have, then the rest of the catalog, coming soon. Slack's and Telegram's rows open their
//! bots, each opening its page. What the page shows and checks is here, where unit tests reach
//! it; `integrations_view` draws it.
//!
//! Adding a bot puts its tokens into the machine's hub as machine-level secrets, in a set of
//! the bot's own granted to the machine for its own use ([`BotSetup`]), then the bot on the
//! machine. The tokens go to the hub and never come back to a client.

use herder_client_core::{ConnectionState, Machine};
use herder_protocol::{
    Bot, BotDefaults, BotId, BotKind, BotState, BotStatus, BotUser, CommandResult, HostId,
    PermissionMode, Provider, Role, SecretRef,
};

/// An integration of the catalog.
pub struct Integration {
    pub name: &'static str,
    /// Its logo, by its file among the Mac app's.
    pub logo: &'static str,
    /// The bot it installs as; `None` for one that is coming soon, which has no action.
    pub installs: Option<BotKind>,
}

pub const CATALOG: &[Integration] = &[
    Integration {
        name: "Slack",
        logo: "slack",
        installs: Some(BotKind::Slack),
    },
    Integration {
        name: "Telegram",
        logo: "telegram",
        installs: Some(BotKind::Telegram),
    },
    Integration {
        name: "GitHub",
        logo: "github",
        installs: None,
    },
    Integration {
        name: "Linear",
        logo: "linear",
        installs: None,
    },
    Integration {
        name: "Jira",
        logo: "jira",
        installs: None,
    },
    Integration {
        name: "Sentry",
        logo: "sentry",
        installs: None,
    },
    Integration {
        name: "Discord",
        logo: "discord",
        installs: None,
    },
    Integration {
        name: "Playwright",
        logo: "playwright",
        installs: None,
    },
    Integration {
        name: "Figma",
        logo: "figma",
        installs: None,
    },
    Integration {
        name: "Postgres",
        logo: "postgresql",
        installs: None,
    },
    Integration {
        name: "PagerDuty",
        logo: "pagerduty",
        installs: None,
    },
];

/// The logo of the integration a bot of `kind` belongs to.
pub fn kind_logo(kind: BotKind) -> Option<&'static str> {
    CATALOG
        .iter()
        .find(|integration| integration.installs == Some(kind))
        .map(|integration| integration.logo)
}

/// A chat's name.
pub fn kind_label(kind: BotKind) -> &'static str {
    match kind {
        BotKind::Slack => "Slack",
        BotKind::Telegram => "Telegram",
        BotKind::Unknown => "Chat",
    }
}

/// A bot's connection, in a word or two.
pub fn state_label(state: BotState) -> &'static str {
    match state {
        BotState::Connecting => "Connecting",
        BotState::Connected => "Connected",
        BotState::WaitingForHub => "Waiting for the hub",
        BotState::TokenRejected => "Token rejected",
        BotState::Unsupported => "Not supported here",
        BotState::Unknown => "Unknown",
    }
}

/// What to do about a bot's connection, in a few words, when anything; [`state_fix`] says why.
pub fn state_action(state: BotState) -> Option<&'static str> {
    match state {
        BotState::WaitingForHub => Some("Check the hub"),
        BotState::TokenRejected => Some("Add the bot again with new tokens"),
        BotState::Unsupported => Some("Update herder on this machine"),
        BotState::Connecting | BotState::Connected | BotState::Unknown => None,
    }
}

/// What to do about a bot's connection, when anything.
pub fn state_fix(state: BotState) -> Option<&'static str> {
    match state {
        BotState::WaitingForHub => Some(
            "The machine cannot read the bot’s tokens from its hub. It retries; check the hub \
             is up and its set is granted to the machine.",
        ),
        BotState::TokenRejected => {
            Some("The chat refused the bot’s tokens. Add the bot again with new ones.")
        }
        BotState::Unsupported => Some("This machine’s herder cannot run bots of this kind yet."),
        BotState::Connecting | BotState::Connected | BotState::Unknown => None,
    }
}

/// How a state reads: its dot's tone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Success,
    Info,
    Neutral,
    Warning,
    Danger,
}

impl Tone {
    /// Its CSS class.
    pub fn class(self) -> &'static str {
        match self {
            Tone::Success => "success",
            Tone::Info => "info",
            Tone::Neutral => "neutral",
            Tone::Warning => "warning",
            Tone::Danger => "danger",
        }
    }
}

pub fn state_tone(state: BotState) -> Tone {
    match state {
        BotState::Connected => Tone::Success,
        BotState::Connecting => Tone::Info,
        BotState::WaitingForHub | BotState::Unknown => Tone::Neutral,
        BotState::TokenRejected | BotState::Unsupported => Tone::Danger,
    }
}

/// Whether `machine` is a hub: it lists hosts, or says how full it is.
pub fn is_hub(machine: &Machine) -> bool {
    !machine.hosts.is_empty() || machine.hub.is_some()
}

/// The machines whose bots this browser lists: connected daemons it owns, not hubs.
pub fn bot_machines(machines: &[Machine]) -> Vec<&Machine> {
    machines
        .iter()
        .filter(|m| {
            m.role == Some(Role::Owner) && m.connection == ConnectionState::Connected && !is_hub(m)
        })
        .collect()
}

/// Whether this browser owns a machine, the only ones who see Integrations: installing one
/// keeps its tokens on a machine.
pub fn shows_integrations(machines: &[Machine]) -> bool {
    machines.iter().any(|m| m.role == Some(Role::Owner))
}

/// A machine's bots, as it last listed them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachineBots {
    /// `None` while asking.
    pub bots: Option<Result<Vec<Bot>, String>>,
    pub statuses: Vec<BotStatus>,
    /// The hub the machine is linked to, whose people's messages its bots send to their
    /// personal agents; `None` when it is linked to none, or has not said.
    pub hub: Option<herder_protocol::LinkedHub>,
}

impl MachineBots {
    pub fn list(&self) -> &[Bot] {
        match &self.bots {
            Some(Ok(bots)) => bots,
            _ => &[],
        }
    }

    pub fn bot(&self, bot_id: &BotId) -> Option<&Bot> {
        self.list().iter().find(|bot| &bot.bot_id == bot_id)
    }

    pub fn status(&self, bot_id: &BotId) -> Option<&BotStatus> {
        self.statuses.iter().find(|status| &status.bot_id == bot_id)
    }
}

/// A bot as an installed integration: one this browser manages opens as its page; one it
/// can't says why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledBot {
    pub host_id: HostId,
    pub bot_id: BotId,
    pub kind: BotKind,
    pub name: String,
    pub machine: String,
    pub state: Option<BotState>,
    pub people: Option<usize>,
    pub reason: Option<String>,
}

impl InstalledBot {
    /// "studio · 2 people", or why this browser can't manage it. Its kind's page lists it, so
    /// the kind goes unsaid.
    pub fn detail(&self) -> String {
        if let Some(reason) = &self.reason {
            return reason.clone();
        }
        let mut parts = vec![self.machine.clone()];
        if let Some(people) = self.people {
            parts.push(people_count(people));
        }
        parts.join(" · ")
    }
}

pub fn people_count(people: usize) -> String {
    if people == 1 {
        "1 person".to_owned()
    } else {
        format!("{people} people")
    }
}

/// The bots of the machines this browser lists bots of, by name, as `bots` has them; then each
/// bot the sessions name as theirs that this browser can't manage, with why: its machine is
/// offline, owned by someone else or reached only through a hub, or no longer has it.
pub fn installed(
    machines: &[Machine],
    bots: &dyn Fn(&HostId) -> Option<MachineBots>,
) -> Vec<InstalledBot> {
    let mut managed: Vec<InstalledBot> = bot_machines(machines)
        .into_iter()
        .flat_map(|machine| {
            let list = bots(&machine.host_id).unwrap_or_default();
            list.list()
                .iter()
                .map(|bot| InstalledBot {
                    host_id: machine.host_id.clone(),
                    bot_id: bot.bot_id.clone(),
                    kind: bot.kind,
                    name: bot.name.clone(),
                    machine: machine.name.clone(),
                    state: list.status(&bot.bot_id).map(|status| status.state),
                    people: Some(bot.allow.len()),
                    reason: None,
                })
                .collect::<Vec<_>>()
        })
        .collect();
    managed.sort_by(|a, b| (&a.name, &a.machine).cmp(&(&b.name, &b.machine)));
    // The bots the sessions came from, each once, by its host.
    let mut seen: Vec<(HostId, BotId, BotKind)> = Vec::new();
    for machine in machines {
        for head in &machine.sessions {
            if let Some(origin) = &head.origin {
                let host = head.host_id.clone().unwrap_or(machine.host_id.clone());
                if !seen
                    .iter()
                    .any(|(h, b, _)| h == &host && b == &origin.bot_id)
                {
                    seen.push((host, origin.bot_id.clone(), origin.kind));
                }
            }
        }
    }
    seen.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    let unmanaged = seen.into_iter().filter_map(|(host_id, bot_id, kind)| {
        let paired = machines.iter().find(|m| m.host_id == host_id && !is_hub(m));
        let name = paired.map(|m| m.name.clone()).unwrap_or_else(|| {
            machines
                .iter()
                .flat_map(|m| &m.hosts)
                .find(|h| h.host_id == host_id)
                .map_or_else(|| host_id.to_string(), |h| h.host_name.clone())
        });
        let listed = bots(&host_id);
        let reason = match paired {
            Some(m) if m.connection != ConnectionState::Connected => format!("{name} is offline."),
            Some(m) if m.role != Some(Role::Owner) => {
                format!("Only {name}’s owners manage its bots.")
            }
            Some(_) => match listed.as_ref().and_then(|b| b.bots.as_ref()) {
                Some(Ok(list)) if !list.iter().any(|b| b.bot_id == bot_id) => {
                    format!("{name} no longer has this bot.")
                }
                _ => return None,
            },
            None => format!(
                "This browser reaches {name} only through a hub; add {name} to manage its bots."
            ),
        };
        Some(InstalledBot {
            name: listed
                .as_ref()
                .and_then(|b| b.bot(&bot_id))
                .map_or_else(|| bot_id.to_string(), |b| b.name.clone()),
            host_id,
            bot_id,
            kind,
            machine: name,
            state: None,
            people: None,
            reason: Some(reason),
        })
    });
    managed.extend(unmanaged);
    managed
}

/// What an Integrations row says of every bot of its kind, in one line, and whether there is
/// none yet: then the row offers Set up rather than opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub text: String,
    /// The tone of the dot before the text; `None` for none.
    pub tone: Option<Tone>,
    pub set_up: bool,
}

impl Summary {
    fn plain(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            tone: None,
            set_up: false,
        }
    }

    fn toned(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone: Some(tone),
            set_up: false,
        }
    }

    fn not_set_up() -> Self {
        Self {
            set_up: true,
            ..Self::plain("Not set up")
        }
    }

    /// Slack's or Telegram's, from the fleet's `bots` of every kind: "Not set up",
    /// "1 workspace · Connected", "2 bots · 1 needs attention". Empty while machines are still
    /// asked and none is known yet; `failed` when a machine could not list its bots.
    pub fn bots(bots: &[InstalledBot], kind: BotKind, asking: bool, failed: bool) -> Self {
        let listed: Vec<&InstalledBot> = bots.iter().filter(|bot| bot.kind == kind).collect();
        if listed.is_empty() {
            return if asking {
                Self::plain("")
            } else if failed {
                Self::toned("Couldn’t list the bots", Tone::Warning)
            } else {
                Self::not_set_up()
            };
        }
        let noun = if kind == BotKind::Slack {
            "workspace"
        } else {
            "bot"
        };
        let count = match listed.len() {
            1 => format!("1 {noun}"),
            n => format!("{n} {noun}s"),
        };
        let attention = listed
            .iter()
            .filter(|bot| bot.state.and_then(state_action).is_some())
            .count();
        if attention > 0 {
            let verb = if attention == 1 { "needs" } else { "need" };
            return Self::toned(
                format!("{count} · {attention} {verb} attention"),
                Tone::Warning,
            );
        }
        let states: Vec<BotState> = listed.iter().filter_map(|bot| bot.state).collect();
        match states.first() {
            Some(&state) if states.len() == listed.len() && states.iter().all(|s| *s == state) => {
                Self::toned(
                    format!("{count} · {}", state_label(state)),
                    state_tone(state),
                )
            }
            _ => Self::plain(&count),
        }
    }
}

/// A bot being added, from the Add bot form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotSetup {
    pub kind: BotKind,
    pub name: String,
    /// The machine's name, the bot's when it has none.
    pub machine: String,
    pub token: String,
    pub app_token: String,
}

impl BotSetup {
    const BOT_TOKEN: &str = "BOT_TOKEN";
    const APP_TOKEN: &str = "APP_TOKEN";

    fn bot_name(&self) -> &str {
        if self.name.is_empty() {
            &self.machine
        } else {
            &self.name
        }
    }

    /// The bot's id, from its name: lowercase letters, digits and single hyphens.
    pub fn bot_id(&self) -> String {
        let lower = self.bot_name().to_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
            .filter(|word| !word.is_empty())
            .collect();
        words.join("-").chars().take(48).collect()
    }

    /// The hub's secret set that holds its tokens.
    pub fn secret_set(&self) -> String {
        format!("bot-{}", self.bot_id())
    }

    /// Each token: its secret's name, its value and what it is.
    pub fn tokens(&self) -> Vec<(&'static str, String, &'static str)> {
        let mut tokens = vec![(Self::BOT_TOKEN, self.token.clone(), "bot")];
        if self.kind == BotKind::Slack {
            tokens.push((Self::APP_TOKEN, self.app_token.clone(), "app-level"));
        }
        tokens
    }

    /// The bot to put, or what is wrong with the form.
    pub fn bot(&self) -> Result<Bot, String> {
        if self.bot_id().is_empty() {
            return Err("Name the bot, as the chat shows it, such as trash-can.".to_owned());
        }
        if self.kind == BotKind::Slack {
            if !self.token.starts_with("xoxb-") {
                return Err("The bot token starts with xoxb-.".to_owned());
            }
            if !self.app_token.starts_with("xapp-") {
                return Err("The app-level token starts with xapp-.".to_owned());
            }
        } else if self.token.is_empty() {
            return Err("Enter the bot’s token.".to_owned());
        }
        let set = self.secret_set();
        Ok(Bot {
            bot_id: BotId::new(self.bot_id()),
            kind: self.kind,
            name: self.bot_name().to_owned(),
            token: SecretRef {
                set: Some(set.clone()),
                name: Self::BOT_TOKEN.to_owned(),
            },
            app_token: (self.kind == BotKind::Slack).then(|| SecretRef {
                set: Some(set.clone()),
                name: Self::APP_TOKEN.to_owned(),
            }),
            allow: Vec::new(),
            defaults: BotDefaults::default(),
            channel_bindings: Vec::new(),
            instructions: None,
        })
    }
}

/// How Slack or Telegram makes a bot, for the Add bot form.
pub fn setup_help(kind: BotKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        BotKind::Telegram => (
            "Ask BotFather for a new bot, then paste the token it gives.",
            "BotFather",
            "https://t.me/BotFather",
        ),
        _ => (
            "Create a Slack app with Socket Mode, install it to your workspace, then paste its \
             bot token (xoxb-) and an app-level token (xapp-).",
            "api.slack.com/apps",
            "https://api.slack.com/apps?new_app=1",
        ),
    }
}

/// The hub that keeps `host_id`'s secrets, which this browser owns, from the machine's
/// `get_hub_link` answer `link`; or why a bot can't be added there.
pub fn secrets_hub(
    machines: &[Machine],
    host_id: &HostId,
    link: &CommandResult,
) -> Result<HostId, String> {
    let CommandResult::HubLink { is_hub, hub, .. } = link else {
        return Err("The machine did not say where it backs up.".to_owned());
    };
    if *is_hub {
        return Err("A hub runs no bots.".to_owned());
    }
    let Some(hub) = hub else {
        return Err(
            "The machine is linked to no hub, which keeps the bot’s tokens. Link it to \
                    one first."
                .to_owned(),
        );
    };
    if !hub.secrets {
        return Err(
            "The machine fetches no secrets from its hub. Turn on Secrets for it first.".to_owned(),
        );
    }
    machines
        .iter()
        .find(|m| {
            m.fingerprint.eq_ignore_ascii_case(&hub.fingerprint)
                && m.role == Some(Role::Owner)
                && &m.host_id != host_id
        })
        .map(|m| m.host_id.clone())
        .ok_or_else(|| "Add the machine’s hub to this browser, as its owner.".to_owned())
}

/// What a person may do with a bot, as a preset of [`BotUser`]'s five switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BotRole {
    Driver,
    Owner,
    Approver,
    Watcher,
    Custom,
}

impl BotRole {
    pub const PRESETS: [BotRole; 4] = [Self::Driver, Self::Owner, Self::Approver, Self::Watcher];

    /// The preset's switches: DM, channels, approve, notify, owner.
    fn switches(self) -> Option<(bool, bool, bool, bool, bool)> {
        match self {
            Self::Driver => Some((true, true, false, false, false)),
            Self::Owner => Some((true, true, true, false, true)),
            Self::Approver => Some((true, true, true, false, false)),
            Self::Watcher => Some((false, false, false, true, false)),
            Self::Custom => None,
        }
    }

    pub fn of(user: &BotUser) -> Self {
        let switches = (
            user.dm,
            user.channels,
            user.approve,
            user.notify,
            user.owner,
        );
        Self::PRESETS
            .into_iter()
            .find(|role| role.switches() == Some(switches))
            .unwrap_or(Self::Custom)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Driver => "Driver",
            Self::Owner => "Owner",
            Self::Approver => "Approver",
            Self::Watcher => "Watcher",
            Self::Custom => "Custom",
        }
    }

    pub fn apply(self, user: &mut BotUser) {
        if let Some((dm, channels, approve, notify, owner)) = self.switches() {
            user.dm = dm;
            user.channels = channels;
            user.approve = approve;
            user.notify = notify;
            user.owner = owner;
        }
    }
}

/// What each role means.
pub const LEGEND: &str = "Driver: starts sessions in DMs and channels. Approver: a driver who \
                          may also press Allow. Owner: an approver who also manages the bot \
                          from chat, binding channels and changing its memory. Watcher: only \
                          gets notified. Custom: any mix of a person's switches.";

/// What removing a bot loses for good.
pub const BOT_REMOVAL_LOSS: &str = "herder deletes its settings. To bring it back, add the bot \
                                    again and set up its people and channels anew.";

/// What removing `bot` takes with it from the machine's config: its tokens stay in the hub
/// and its sessions on the machine.
pub fn bot_removal(bot: &Bot) -> Vec<String> {
    let channels = bot.channel_bindings.len();
    let mut settings = Vec::new();
    if !bot.allow.is_empty() {
        settings.push(format!("its {}", people_count(bot.allow.len())));
    }
    match channels {
        0 => {}
        1 => settings.push("1 channel".to_owned()),
        n => settings.push(format!("{n} channels")),
    }
    if bot.instructions.is_some() {
        settings.push("its instructions".to_owned());
    }
    settings.push("its defaults for new threads".to_owned());
    let settings = match settings.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, [first])) => format!("{first} and {last}"),
        Some((last, rest)) => format!("{}, and {last}", rest.join(", ")),
        None => String::new(),
    };
    let kind = kind_label(bot.kind);
    vec![
        format!("It stops answering in {kind} now."),
        format!("Its settings: {settings}."),
    ]
}

/// What a person may do, in a few words: "DMs, channels, approves".
pub fn abilities(user: &BotUser) -> String {
    let parts: Vec<&str> = [
        (user.dm, "DMs"),
        (user.channels, "channels"),
        (user.approve, "approves"),
        (user.notify, "notified"),
        (user.owner, "manages"),
    ]
    .into_iter()
    .filter_map(|(on, what)| on.then_some(what))
    .collect();
    match parts.as_slice() {
        [] => "Nothing yet".to_owned(),
        ["DMs"] => "DMs only".to_owned(),
        _ => {
            let line = parts.join(", ");
            let mut chars = line.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// The title of what a bot on a machine linked to a hub does.
pub const PERSONAL_AGENTS_TITLE: &str = "Each person talks to their own personal agent";

/// How a bot on a machine linked to `hub` works.
pub fn personal_agents(hub: &str) -> String {
    format!(
        "Linked to {hub}. A direct message or a mention goes to the sender’s personal agent, \
         which answers in the thread. Reply there to answer its questions; Stop stops it. Link \
         each person above to their herder user: anyone not linked reaches no agent."
    )
}

/// The person a member ID and name make: every switch but Notify on, and Owner too when they
/// are the bot's first.
pub fn person(member: &str, name: &str, people: &[BotUser]) -> Result<BotUser, String> {
    let id = member.trim().to_uppercase();
    let name = name.trim();
    if id.is_empty() || name.is_empty() {
        return Err("Give their member ID and name.".to_owned());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return Err(
            "A member ID is letters and digits, such as U012AB3CD: Slack shows it in their \
             profile, under ⋯ › Copy member ID."
                .to_owned(),
        );
    }
    if people.iter().any(|u| u.external_user_id == id) {
        return Err(format!("{id} is on the list already."));
    }
    Ok(BotUser {
        external_user_id: id,
        display_name: name.to_owned(),
        dm: true,
        channels: true,
        approve: true,
        notify: false,
        owner: people.is_empty(),
        user_id: None,
    })
}

pub fn provider_name(provider: &Provider) -> String {
    herder_client_core::catalog_entry(provider).map_or_else(
        || provider.as_str().to_owned(),
        |e| e.display_name.to_owned(),
    )
}

/// The permission modes a bot's new threads may run with, in order.
pub const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AutoEdit,
    PermissionMode::FullAccess,
];

pub fn mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ReadOnly => "Read only",
        PermissionMode::Ask => "Ask",
        PermissionMode::AutoEdit => "Auto edit",
        PermissionMode::FullAccess => "Full access",
    }
}

/// The providers a bot's new threads may run on at `machine`: its accounts', then the one
/// the bot has when none of them is.
pub fn bot_providers(machine: &Machine, defaults: &BotDefaults) -> Vec<Provider> {
    let mut providers: Vec<Provider> = Vec::new();
    for account in &machine.accounts {
        if !providers.contains(&account.provider) {
            providers.push(account.provider.clone());
        }
    }
    if let Some(provider) = &defaults.provider
        && !providers.contains(provider)
    {
        providers.push(provider.clone());
    }
    providers
}

/// The models of the provider a bot's new threads run on, by id and name, with the one the bot
/// has when the catalog has not.
pub fn bot_models(defaults: &BotDefaults) -> Vec<(String, String)> {
    let mut models: Vec<(String, String)> = defaults
        .provider
        .as_ref()
        .and_then(herder_client_core::catalog_entry)
        .map(|entry| {
            entry
                .models
                .iter()
                .map(|m| (m.id.to_owned(), m.name.to_owned()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(model) = &defaults.model
        && !models.iter().any(|(id, _)| id == model)
    {
        models.push((model.clone(), model.clone()));
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(id: &str, kind: BotKind, state: Option<BotState>, reason: Option<&str>) -> InstalledBot {
        InstalledBot {
            host_id: HostId::new("devbox"),
            bot_id: BotId::new(id),
            kind,
            name: id.to_owned(),
            machine: "devbox".to_owned(),
            state,
            people: Some(1),
            reason: reason.map(str::to_owned),
        }
    }

    /// Several bots of a kind are one row, whose line counts them and says how they stand.
    #[test]
    fn a_kinds_bots_are_one_row_that_says_how_they_stand() {
        let slack = BotKind::Slack;
        let one = [bot("draugelis", slack, Some(BotState::Connected), None)];
        assert_eq!(
            Summary::bots(&one, slack, false, false),
            Summary::toned("1 workspace · Connected", Tone::Success)
        );
        assert_eq!(
            Summary::bots(&one, BotKind::Telegram, false, false),
            Summary::not_set_up()
        );
        assert_eq!(Summary::bots(&[], slack, true, false), Summary::plain(""));
        assert_eq!(
            Summary::bots(&[], slack, false, true).text,
            "Couldn’t list the bots"
        );
        let two = [
            bot("draugelis", slack, Some(BotState::Connected), None),
            bot("acme-ops", slack, Some(BotState::TokenRejected), None),
        ];
        assert_eq!(
            Summary::bots(&two, slack, false, false),
            Summary::toned("2 workspaces · 1 needs attention", Tone::Warning)
        );
        let mixed = [
            bot("a", slack, Some(BotState::Connected), None),
            bot("b", slack, None, Some("devbox is offline.")),
        ];
        assert_eq!(
            Summary::bots(&mixed, slack, false, false),
            Summary::plain("2 workspaces")
        );
    }

    #[test]
    fn a_bots_id_comes_from_its_name_and_its_tokens_are_checked() {
        let mut setup = BotSetup {
            kind: BotKind::Slack,
            name: "Trash Can!".to_owned(),
            machine: "studio".to_owned(),
            token: "xoxb-1".to_owned(),
            app_token: "nope".to_owned(),
        };
        assert_eq!(setup.bot_id(), "trash-can");
        assert_eq!(
            setup.bot().err().as_deref(),
            Some("The app-level token starts with xapp-.")
        );
        setup.app_token = "xapp-1".to_owned();
        let bot = setup.bot().expect("a bot");
        assert_eq!(bot.token.to_string(), "bot-trash-can/BOT_TOKEN");
        assert_eq!(
            bot.app_token.map(|t| t.to_string()).as_deref(),
            Some("bot-trash-can/APP_TOKEN")
        );
        setup.name.clear();
        assert_eq!(setup.bot_id(), "studio");
        let telegram = BotSetup {
            kind: BotKind::Telegram,
            token: String::new(),
            ..setup
        };
        assert_eq!(
            telegram.bot().err().as_deref(),
            Some("Enter the bot’s token.")
        );
        assert_eq!(telegram.tokens().len(), 1);
    }

    #[test]
    fn removing_a_bot_says_what_goes_with_it() {
        let setup = BotSetup {
            kind: BotKind::Slack,
            name: "trash-can".to_owned(),
            machine: "studio".to_owned(),
            token: "xoxb-1".to_owned(),
            app_token: "xapp-1".to_owned(),
        };
        let mut bot = setup.bot().expect("a bot");
        bot.channel_bindings.push(herder_protocol::ChannelBinding {
            channel_id: "C04WEB0001".to_owned(),
            project_id: herder_protocol::ProjectId::new("web"),
        });
        assert_eq!(
            bot_removal(&bot),
            [
                "It stops answering in Slack now.",
                "Its settings: 1 channel and its defaults for new threads."
            ]
        );
    }

    #[test]
    fn a_persons_switches_read_as_a_role() {
        let mut user = person("u012", "Sam", &[]).expect("a person");
        assert_eq!(BotRole::of(&user), BotRole::Owner);
        BotRole::Watcher.apply(&mut user);
        assert_eq!(BotRole::of(&user), BotRole::Watcher);
        user.dm = true;
        assert_eq!(BotRole::of(&user), BotRole::Custom);
        assert_eq!(abilities(&user), "DMs, notified");
        assert!(person("U012", "Kim", std::slice::from_ref(&user)).is_err());
        assert!(person("U-12", "Kim", &[]).is_err());
    }

    #[test]
    fn a_bots_tokens_go_to_the_hub_the_machine_fetches_secrets_from() {
        let hub = machine("hub", "home-hub", "ab12");
        let studio = machine("studio", "studio", "cd34");
        let machines = [hub, studio];
        let linked = |secrets| CommandResult::HubLink {
            is_hub: false,
            hub: Some(herder_protocol::LinkedHub {
                address: "hub.lan:7447".to_owned(),
                fingerprint: "AB12".to_owned(),
                backup: true,
                secrets,
                cliproxyapi: None,
            }),
            volume: None,
            local_hub: false,
        };
        let studio = HostId::new("studio");
        assert_eq!(
            secrets_hub(&machines, &studio, &linked(true)),
            Ok(HostId::new("hub"))
        );
        assert!(
            secrets_hub(&machines, &studio, &linked(false))
                .unwrap_err()
                .contains("Secrets")
        );
        let alone = CommandResult::HubLink {
            is_hub: false,
            hub: None,
            volume: None,
            local_hub: false,
        };
        assert!(
            secrets_hub(&machines, &studio, &alone)
                .unwrap_err()
                .contains("no hub")
        );
        assert!(
            secrets_hub(&machines[1..], &studio, &linked(true))
                .unwrap_err()
                .contains("Add the machine’s hub")
        );
    }

    fn machine(id: &str, name: &str, fingerprint: &str) -> Machine {
        serde_json::from_value(serde_json::json!({
            "host_id": id,
            "name": name,
            "addresses": [],
            "address": null,
            "fingerprint": fingerprint,
            "connection": "Connected",
            "quality": herder_client_core::ConnectionQuality::default(),
            "role": "owner",
            "user_id": null,
            "person_id": null,
            "herder_version": null,
            "sessions": [],
            "hosts": [],
            "projects": [],
            "accounts": [],
            "failover": {"pin": false},
            "providers": [],
            "terminals": [],
            "resources": null,
            "session_usage": {},
            "hub": null,
            "skills": null,
            "session_skills": {},
            "update": null,
            "approvals": [],
        }))
        .expect("a machine")
    }
}
