//! Providers and accounts as the web app lists them: every machine's accounts grouped by
//! provider and login, what is signed out, what is missing on some machines, and the account
//! the Add account form sends. Provider logins run in the vendor CLI on the machine: the
//! browser only shows what that login prints, its URL or code, and never sees a token.
//! Unit tests cover all of it; the pages are `providers_view`.

use herder_client_core::{ConnectionState, Machine, NewAccount};
use herder_protocol::{
    Account, AccountId, CommandBody, HostId, Provider, Role, SecretValue, TerminalPurpose,
};

/// The providers the Add account form offers first, as the apps do.
pub const PROVIDERS: [Provider; 4] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Cursor,
    Provider::Opencode,
];

/// The providers the Add account form offers: [`PROVIDERS`], then any other a machine runs.
pub fn providers(machines: &[Machine]) -> Vec<Provider> {
    let mut all = PROVIDERS.to_vec();
    for machine in machines {
        let theirs = machine
            .accounts
            .iter()
            .map(|a| &a.provider)
            .chain(machine.providers.iter().map(|p| &p.provider));
        for provider in theirs {
            if !all.contains(provider) {
                all.push(provider.clone());
            }
        }
    }
    all
}

/// Whether the provider's CLI can be pointed at an API server.
pub fn supports_endpoint(provider: &Provider) -> bool {
    matches!(provider, Provider::Claude | Provider::Codex)
}

/// Whether `machine` runs sessions: a hub runs none.
fn runs_sessions(machine: &Machine) -> bool {
    machine.hosts.is_empty()
}

/// One account of a login, on one machine.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub host_id: HostId,
    pub machine: String,
    pub account: Account,
    /// Whether this browser owns the machine: only an owner changes its accounts.
    pub owner: bool,
}

/// A login: the accounts of one provider with the same email, or else the same label, on
/// every machine that has it.
#[derive(Clone, Debug, PartialEq)]
pub struct Login {
    pub provider: Provider,
    /// The email it is logged in as, else its label.
    pub title: String,
    pub places: Vec<Place>,
}

impl Login {
    /// Whether the account on some machine needs logging in again.
    pub fn signed_out(&self) -> bool {
        self.places.iter().any(|p| p.account.needs_login.is_some())
    }

    /// Its tightest usage window, as "<window> · <n>% left".
    pub fn headroom(&self) -> Option<String> {
        self.places
            .iter()
            .flat_map(|p| &p.account.usage)
            .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
            .map(|w| {
                let left = (100.0 - w.used_percent).clamp(0.0, 100.0).round();
                format!("{} · {left}% left", w.window)
            })
    }
}

/// A provider with its logins.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub provider: Provider,
    pub logins: Vec<Login>,
}

/// Every login of every machine that runs sessions, grouped by provider in the order of
/// [`providers`], each login by its title.
pub fn groups(machines: &[Machine]) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for machine in machines.iter().filter(|m| runs_sessions(m)) {
        for account in &machine.accounts {
            let title = account
                .email
                .clone()
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| account.label.clone());
            let place = Place {
                host_id: machine.host_id.clone(),
                machine: machine.name.clone(),
                account: account.clone(),
                owner: machine.role == Some(Role::Owner),
            };
            let at = match groups.iter().position(|g| g.provider == account.provider) {
                Some(at) => at,
                None => {
                    groups.push(Group {
                        provider: account.provider.clone(),
                        logins: Vec::new(),
                    });
                    groups.len() - 1
                }
            };
            let logins = &mut groups[at].logins;
            match logins.iter_mut().find(|l| l.title == title) {
                Some(login) => login.places.push(place),
                None => logins.push(Login {
                    provider: account.provider.clone(),
                    title,
                    places: vec![place],
                }),
            }
        }
    }
    let order = providers(machines);
    groups.sort_by_key(|g| order.iter().position(|p| p == &g.provider));
    for group in &mut groups {
        group
            .logins
            .sort_by_key(|l| (l.title.to_lowercase(), l.title.clone()));
    }
    groups
}

/// An account found by its machine and id.
pub fn find<'a>(
    machines: &'a [Machine],
    host_id: &HostId,
    account_id: &AccountId,
) -> Option<(&'a Machine, &'a Account)> {
    let machine = machines.iter().find(|m| &m.host_id == host_id)?;
    let account = machine
        .accounts
        .iter()
        .find(|a| &a.account_id == account_id)?;
    Some((machine, account))
}

/// A login some machines lack: what to add, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct Gap {
    pub login: Login,
    /// The owned, connected machines that run sessions without it.
    pub missing: Vec<(HostId, String)>,
}

/// The logins, other than API servers and the hub's, that some owned, connected machine
/// running sessions lacks: Set up adds each there with the provider's own login.
pub fn gaps(machines: &[Machine]) -> Vec<Gap> {
    let able: Vec<&Machine> = machines
        .iter()
        .filter(|m| {
            runs_sessions(m)
                && m.role == Some(Role::Owner)
                && m.connection == ConnectionState::Connected
        })
        .collect();
    groups(machines)
        .into_iter()
        .flat_map(|g| g.logins)
        .filter(|login| {
            login.places.iter().all(|p| {
                p.account.endpoint.is_none()
                    && p.account.provided_by_hub.is_none()
                    && !p.account.hub_proxy
            })
        })
        .filter_map(|login| {
            let missing: Vec<(HostId, String)> = able
                .iter()
                .filter(|m| !login.places.iter().any(|p| p.host_id == m.host_id))
                .map(|m| (m.host_id.clone(), m.name.clone()))
                .collect();
            (!missing.is_empty()).then_some(Gap { login, missing })
        })
        .collect()
}

/// How an account signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The provider's own login, in a terminal on the machine.
    Login,
    /// An API server: its URL and client key.
    Endpoint,
}

/// An account to add, as the form has it.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub provider: Provider,
    pub kind: Kind,
    pub label: String,
    pub config_dir: String,
    pub url: String,
    pub key: String,
}

impl Draft {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            kind: Kind::Login,
            label: String::new(),
            config_dir: String::new(),
            url: String::new(),
            key: String::new(),
        }
    }

    /// Whether it is an API server's account: chosen, for a provider that can.
    pub fn uses_endpoint(&self) -> bool {
        self.kind == Kind::Endpoint && supports_endpoint(&self.provider)
    }

    /// What is wrong with a field, as the form says it.
    pub fn problem(&self) -> Option<&'static str> {
        if self.uses_endpoint() {
            let url = self.url.trim();
            if !url.is_empty() && !valid_endpoint(url) {
                return Some("Use an http:// or https:// URL.");
            }
            return None;
        }
        let dir = self.config_dir.trim();
        if !dir.is_empty()
            && (dir.contains('\0') || !(dir.starts_with('/') || dir.starts_with("~/")))
        {
            return Some("Use an absolute path or a path starting with ~/.");
        }
        None
    }

    /// Whether every field it needs is filled in and valid.
    pub fn complete(&self) -> bool {
        self.problem().is_none()
            && (!self.uses_endpoint()
                || (valid_endpoint(self.url.trim()) && !self.key.trim().is_empty()))
    }

    /// The account a machine whose ids are `taken` is asked to add: the first id free there,
    /// named after the label; the label typed, else one suggested from the id.
    pub fn account(&self, taken: &[AccountId]) -> NewAccount {
        let label = clean(&self.label);
        let id = next_id(&self.provider, taken, label.as_deref());
        NewAccount {
            label: Some(label.unwrap_or_else(|| suggested_label(&id, &self.provider))),
            account_id: id,
            provider: self.provider.clone(),
            config_dir: clean(&self.config_dir),
        }
    }

    /// The command adding it as an API server's account on a machine whose ids are `taken`;
    /// `None` unless it is a complete one.
    pub fn endpoint_command(&self, taken: &[AccountId]) -> Option<CommandBody> {
        if !self.uses_endpoint() || !self.complete() {
            return None;
        }
        let key = SecretValue::new(self.key.trim())?;
        let account = self.account(taken);
        Some(CommandBody::AddEndpointAccount {
            account_id: account.account_id,
            provider: account.provider,
            label: account.label,
            endpoint: self.url.trim().to_owned(),
            key: Some(key),
            key_secret: None,
        })
    }
}

fn clean(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// An `http` or `https` URL with a host, as the daemon takes for an endpoint.
pub fn valid_endpoint(text: &str) -> bool {
    url::Url::parse(text).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty())
    })
}

/// The first id not in `taken`: the provider's name, or with a name (an email, whose local
/// part counts, or a label), the provider and that name (`claude-sam`); then the same
/// numbered from 2.
pub fn next_id(provider: &Provider, taken: &[AccountId], name: Option<&str>) -> AccountId {
    let provider = provider.as_str();
    let slug = name.map(|name| {
        let local = name.split('@').next().unwrap_or_default().to_lowercase();
        let slug: String = local
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '.' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        slug.trim_matches(['.', '-']).to_owned()
    });
    let base = match slug {
        Some(slug) if !slug.is_empty() && slug != provider => format!("{provider}-{slug}"),
        _ => provider.to_owned(),
    };
    let free = |id: &str| !taken.iter().any(|t| t.as_str() == id);
    if free(&base) {
        return AccountId::new(base);
    }
    let mut n = 2;
    while !free(&format!("{base}-{n}")) {
        n += 1;
    }
    AccountId::new(format!("{base}-{n}"))
}

/// The ids a new account on `machine` cannot take: its accounts, and the logins running there.
pub fn taken(machine: &Machine) -> Vec<AccountId> {
    let mut taken: Vec<AccountId> = machine
        .accounts
        .iter()
        .map(|a| a.account_id.clone())
        .collect();
    taken.extend(machine.terminals.iter().filter_map(|t| match &t.purpose {
        TerminalPurpose::Login { account_id } => Some(account_id.clone()),
        _ => None,
    }));
    taken
}

/// The label shown until the person types one: the provider's name, numbered as `id` is.
pub fn suggested_label(id: &AccountId, provider: &Provider) -> String {
    let name = provider_title(provider);
    let id = id.as_str();
    if id == provider.as_str() {
        return name;
    }
    match id.strip_prefix(&format!("{}-", provider.as_str())) {
        Some(rest) => format!("{name} {rest}"),
        None => id.to_owned(),
    }
}

/// A provider's name, capitalized, for labels.
pub fn provider_title(provider: &Provider) -> String {
    match provider {
        Provider::Claude => "Claude".to_owned(),
        Provider::Codex => "Codex".to_owned(),
        Provider::Cursor => "Cursor".to_owned(),
        Provider::Grok => "Grok".to_owned(),
        Provider::Opencode => "OpenCode".to_owned(),
        Provider::Gemini => "Gemini".to_owned(),
        Provider::Other(name) => {
            let mut chars = name.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

/// A machine an account can be added on, or why it cannot be from this browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host_id: HostId,
    pub name: String,
    pub problem: Option<String>,
}

/// The machines that run sessions, each with why an account of `provider` can't be added
/// there from this browser: only an owner adds accounts, on a connected machine with the
/// provider's CLI.
pub fn targets(machines: &[Machine], provider: &Provider) -> Vec<Target> {
    machines
        .iter()
        .filter(|m| runs_sessions(m) && m.role.is_some())
        .map(|m| {
            let missing = m
                .providers
                .iter()
                .any(|p| &p.provider == provider && !p.installed);
            let problem = if m.role != Some(Role::Owner) {
                Some("Member: can’t add accounts".to_owned())
            } else if m.connection != ConnectionState::Connected {
                Some("Not connected".to_owned())
            } else if missing {
                Some(format!("{} isn’t installed", provider_title(provider)))
            } else {
                None
            };
            Target {
                host_id: m.host_id.clone(),
                name: m.name.clone(),
                problem,
            }
        })
        .collect()
}

/// A login terminal's output as text: its escape sequences dropped, carriage returns as line
/// ends, so the vendor CLI's URL and code read as it printed them.
pub fn login_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters, then a final byte in @..~.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ST.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// The `https://` links in a login's text, each once, in order: where the person logs in.
pub fn links(text: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>') {
        let Some(at) = word.find("https://") else {
            continue;
        };
        let link = word[at..].trim_end_matches(['.', ',', ')', ']', '\'', ';']);
        if url::Url::parse(link).is_ok() && !links.iter().any(|l| l == link) {
            links.push(link.to_owned());
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder_protocol::{Terminal, TerminalId, UsageWindow};

    fn account(id: &str, provider: Provider, label: &str, email: Option<&str>) -> Account {
        serde_json::from_value(serde_json::json!({
            "account_id": id,
            "provider": provider,
            "label": label,
            "email": email,
            "usage": [],
        }))
        .unwrap_or_else(|err| panic!("an account: {err}"))
    }

    fn machine(id: &str, accounts: Vec<Account>) -> Machine {
        let mut machine: Machine = serde_json::from_value(serde_json::json!({
            "host_id": id,
            "name": id,
            "addresses": [],
            "address": null,
            "fingerprint": "",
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
            "approvals": []
        }))
        .unwrap_or_else(|err| panic!("a machine: {err}"));
        machine.accounts = accounts;
        machine
    }

    #[test]
    fn logins_group_by_provider_and_email_across_machines() {
        let mut work = account("claude", Provider::Claude, "Work", Some("sam@work.com"));
        work.usage = vec![
            UsageWindow {
                window: "5h".into(),
                used_percent: 20.0,
                resets_at: None,
            },
            UsageWindow {
                window: "Week".into(),
                used_percent: 75.0,
                resets_at: None,
            },
        ];
        let devbox = machine(
            "devbox",
            vec![
                work,
                account("codex", Provider::Codex, "Codex", None),
                account("fake", Provider::Other("fake".into()), "Fake", None),
            ],
        );
        let laptop = machine(
            "laptop",
            vec![account(
                "claude-2",
                Provider::Claude,
                "Claude",
                Some("sam@work.com"),
            )],
        );
        let groups = groups(&[devbox, laptop]);
        let shown: Vec<(&str, Vec<(&str, usize)>)> = groups
            .iter()
            .map(|g| {
                let logins = g
                    .logins
                    .iter()
                    .map(|l| (&*l.title, l.places.len()))
                    .collect();
                (g.provider.as_str(), logins)
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("claude", vec![("sam@work.com", 2)]),
                ("codex", vec![("Codex", 1)]),
                ("fake", vec![("Fake", 1)]),
            ]
        );
        assert_eq!(
            groups[0].logins[0].headroom().as_deref(),
            Some("Week · 25% left")
        );
    }

    #[test]
    fn set_up_lists_the_owned_machines_a_login_is_missing_on() {
        let devbox = machine(
            "devbox",
            vec![account("claude", Provider::Claude, "Claude", None)],
        );
        let laptop = machine("laptop", vec![]);
        let mut shared = machine("shared", vec![]);
        shared.role = Some(Role::Member);
        let mut endpoint = account("codex", Provider::Codex, "Proxy", None);
        endpoint.endpoint = Some("http://127.0.0.1:8317".into());
        let mut proxied = machine("proxied", vec![endpoint]);
        proxied.connection = ConnectionState::Connecting;
        let gaps = gaps(&[devbox, laptop, shared, proxied]);
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].login.title, "Claude");
        assert_eq!(
            gaps[0].missing,
            [(HostId::new("laptop"), "laptop".to_owned())]
        );
    }

    #[test]
    fn a_new_account_takes_the_first_free_id_after_its_label() {
        let mut devbox = machine(
            "devbox",
            vec![account("claude", Provider::Claude, "Claude", None)],
        );
        devbox.terminals = vec![Terminal {
            terminal_id: TerminalId::new("t1"),
            purpose: TerminalPurpose::Login {
                account_id: AccountId::new("claude-2"),
            },
        }];
        let taken = taken(&devbox);
        let draft = Draft::new(Provider::Claude);
        let added = draft.account(&taken);
        assert_eq!(added.account_id.as_str(), "claude-3");
        assert_eq!(added.label.as_deref(), Some("Claude 3"));
        let named = Draft {
            label: "Sam Work".into(),
            ..Draft::new(Provider::Claude)
        };
        let added = named.account(&taken);
        assert_eq!(added.account_id.as_str(), "claude-sam-work");
        assert_eq!(added.label.as_deref(), Some("Sam Work"));
        assert_eq!(
            next_id(&Provider::Codex, &[], Some("ann@example.com")).as_str(),
            "codex-ann"
        );
    }

    #[test]
    fn an_api_server_needs_a_url_and_a_key() {
        let mut draft = Draft {
            kind: Kind::Endpoint,
            ..Draft::new(Provider::Claude)
        };
        assert!(!draft.complete());
        draft.url = "ftp://x".into();
        assert_eq!(draft.problem(), Some("Use an http:// or https:// URL."));
        draft.url = "http://127.0.0.1:8317".into();
        assert!(!draft.complete());
        draft.key = "sk-1".into();
        assert!(draft.complete());
        assert!(matches!(
            draft.endpoint_command(&[]),
            Some(CommandBody::AddEndpointAccount { ref endpoint, .. }) if endpoint == "http://127.0.0.1:8317"
        ));
        // A provider that can't use one logs in.
        draft.provider = Provider::Cursor;
        assert!(!draft.uses_endpoint());
        assert_eq!(draft.endpoint_command(&[]), None);
        draft.config_dir = "relative".into();
        assert!(!draft.complete());
    }

    #[test]
    fn only_an_owner_adds_accounts_on_a_connected_machine() {
        let devbox = machine("devbox", vec![]);
        let mut shared = machine("shared", vec![]);
        shared.role = Some(Role::Member);
        let mut away = machine("away", vec![]);
        away.connection = ConnectionState::Connecting;
        let problems: Vec<Option<String>> = targets(&[devbox, shared, away], &Provider::Claude)
            .into_iter()
            .map(|t| t.problem)
            .collect();
        assert_eq!(
            problems,
            [
                None,
                Some("Member: can’t add accounts".into()),
                Some("Not connected".into())
            ]
        );
    }

    #[test]
    fn a_login_shows_the_url_and_code_the_cli_printed() {
        let text = login_text(
            b"\x1b[1mOpen\x1b[0m https://example.com/device?x=1. to log in\r\nCode: \x1b]0;title\x07AB-CD\r",
        );
        assert_eq!(
            text,
            "Open https://example.com/device?x=1. to log in\nCode: AB-CD\n"
        );
        assert_eq!(links(&text), ["https://example.com/device?x=1"]);
    }
}
