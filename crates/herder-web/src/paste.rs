//! What a person pastes to add a machine: a herder link, or the `wss://` address of a machine
//! or its hub. A browser's only way out is a WebSocket, so a bare `host:port` is turned away
//! with where to set up an address it can reach (docs/specs/web-app.md).

use std::str::FromStr;

use herder_client_core::{FleetLink, FleetMachine, LoginUri, OwnUri};

/// Where a machine with no `wss://` address learns to get one.
pub const REMOTE_ACCESS: &str =
    "https://github.com/herder-sh/herder/blob/main/docs/public-access.md";

/// What was pasted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pasted {
    /// A `wss://` (or, at loopback, `ws://`) address: signing in also needs the machine's
    /// fingerprint, which a link carries.
    Address(String),
    /// A `herder://fleet` link another device of the person shared.
    Fleet(FleetLink),
    /// A terminal's `herder://login` link: the machine it waits on.
    Login(LoginUri),
    /// A fresh daemon's `herder://own` link, with its claim code.
    Own(OwnUri),
    /// A `herder://invite` link an owner made.
    Invite(InviteLink),
}

/// Reads what was pasted, or says what is wrong with it.
pub fn read(text: &str) -> Result<Pasted, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Paste a herder link or a wss:// address.".to_owned());
    }
    let link =
        |result: Result<Pasted, herder_client_core::Error>| result.map_err(|e| e.to_string());
    if text.starts_with("herder://fleet") {
        return link(FleetLink::from_str(text).map(Pasted::Fleet));
    }
    if text.starts_with("herder://login") {
        return link(LoginUri::from_str(text).map(Pasted::Login));
    }
    if text.starts_with("herder://own") {
        return link(OwnUri::from_str(text).map(Pasted::Own));
    }
    if text.starts_with("herder://invite") {
        return InviteLink::from_str(text).map(Pasted::Invite);
    }
    if text.starts_with("herder://") {
        return Err("That herder link is not one this browser can open.".to_owned());
    }
    address(text).map(Pasted::Address)
}

/// `text` as an address a browser reaches a machine at.
fn address(text: &str) -> Result<String, String> {
    let url = url::Url::parse(text).map_err(|_| {
        format!("A browser reaches a machine only at a wss:// address. Set one up: {REMOTE_ACCESS}")
    })?;
    let loopback = match url.host() {
        Some(url::Host::Domain(domain)) => domain == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "wss" => Ok(text.to_owned()),
        "ws" if loopback => Ok(text.to_owned()),
        "ws" => Err(
            "Use the machine's wss:// address: a ws:// one works only on this computer.".to_owned(),
        ),
        "https" => {
            let mut wss = url.clone();
            // An https URL of a tunnel is its wss:// address under another scheme.
            wss.set_scheme("wss")
                .map_err(|()| "That address cannot be a wss:// one.".to_owned())?;
            Ok(wss.as_str().trim_end_matches('/').to_owned())
        }
        _ => Err(format!(
            "A browser reaches a machine only at a wss:// address. Set one up: {REMOTE_ACCESS}"
        )),
    }
}

/// A fingerprint as typed or pasted: 64 hex digits, any case, maybe with separators.
pub fn fingerprint(text: &str) -> Result<String, String> {
    let hex: String = text
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-'))
        .collect::<String>()
        .to_ascii_lowercase();
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(hex)
    } else {
        Err("A fingerprint is 64 hex digits: `herder status` on the machine shows it.".to_owned())
    }
}

impl Pasted {
    /// The machines to sign in to with a passkey or a code, hubs first so the machines behind
    /// them are reached through them; `fingerprint` is the one typed for an address.
    pub fn sign_in_targets(&self, fingerprint: &str) -> Result<Vec<FleetMachine>, String> {
        match self {
            Pasted::Address(address) => Ok(vec![FleetMachine::at(
                vec![address.clone()],
                self::fingerprint(fingerprint)?,
            )]),
            Pasted::Fleet(link) => {
                let (hubs, rest): (Vec<_>, Vec<_>) = link
                    .machines
                    .iter()
                    .cloned()
                    .partition(|machine| machine.pass.is_some());
                Ok(hubs.into_iter().chain(rest).collect())
            }
            Pasted::Login(login) => Ok(vec![FleetMachine::at(
                login.hosts.clone(),
                login.fingerprint.clone(),
            )]),
            Pasted::Own(own) => Ok(vec![FleetMachine::at(
                own.hosts.clone(),
                own.fingerprint.clone(),
            )]),
            Pasted::Invite(invite) => Ok(invite
                .machines
                .iter()
                .map(|machine| FleetMachine::at(machine.hosts.clone(), machine.fingerprint.clone()))
                .collect()),
        }
    }

    /// The passkeys a fleet link allows to sign in with: empty for any.
    pub fn passkeys(&self) -> Vec<String> {
        match self {
            Pasted::Fleet(link) => link.person.passkeys.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether the pasted text names its machines' fingerprints, so none is asked for.
    pub fn needs_fingerprint(&self) -> bool {
        matches!(self, Pasted::Address(_))
    }
}

/// A `herder://invite` link, as the apps make it: who invites, and each machine's one-time
/// invite with where it is and its fingerprint.
///
/// `herder://invite?by=Tomas&role=member&host=…&fp=…&invite=…&name=devbox&host=…`: each
/// machine is its `host`s, then its `fp`, `invite` and optional `name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteLink {
    /// Who invites, when the link says.
    pub by: Option<String>,
    /// Whether the link invites an owner, rather than a member.
    pub owner: bool,
    /// The machines, at least one.
    pub machines: Vec<InviteMachine>,
}

/// One machine of an [`InviteLink`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InviteMachine {
    /// Where it listens.
    pub hosts: Vec<String>,
    /// Its certificate's SHA-256, hex.
    pub fingerprint: String,
    /// Its one-time invite token.
    pub invite: String,
    /// What the inviter calls it.
    pub name: Option<String>,
}

impl FromStr for InviteLink {
    type Err = String;

    fn from_str(link: &str) -> Result<Self, String> {
        let query = link
            .trim()
            .strip_prefix("herder://invite?")
            .ok_or_else(|| "That is not a herder://invite link.".to_owned())?;
        let mut parsed = Self {
            by: None,
            owner: false,
            machines: Vec::new(),
        };
        let mut machine = InviteMachine::default();
        let close = |machine: &mut InviteMachine, machines: &mut Vec<InviteMachine>| {
            let machine = std::mem::take(machine);
            if machine.hosts.is_empty()
                || machine.fingerprint.is_empty()
                || machine.invite.is_empty()
            {
                return Err(
                    "The invite link is missing a machine's address, fingerprint or invite."
                        .to_owned(),
                );
            }
            machines.push(machine);
            Ok(())
        };
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            let value = value.into_owned();
            match &*key {
                "host" => {
                    // A host after a fingerprint starts the next machine.
                    if !machine.fingerprint.is_empty() {
                        close(&mut machine, &mut parsed.machines)?;
                    }
                    machine.hosts.push(value);
                }
                "fp" => machine.fingerprint = value,
                "invite" => machine.invite = value,
                "name" => machine.name = Some(value),
                "by" => parsed.by = Some(value),
                "role" => parsed.owner = value == "owner",
                _ => {}
            }
        }
        close(&mut machine, &mut parsed.machines)?;
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "aa00000000000000000000000000000000000000000000000000000000000000";

    #[test]
    fn a_wss_address_is_kept_and_an_https_one_becomes_wss() {
        assert_eq!(
            read(" wss://devbox.example.com/herder ").unwrap(),
            Pasted::Address("wss://devbox.example.com/herder".into())
        );
        assert_eq!(
            read("https://devbox.example.com/").unwrap(),
            Pasted::Address("wss://devbox.example.com".into())
        );
        assert_eq!(
            read("ws://127.0.0.1:7448").unwrap(),
            Pasted::Address("ws://127.0.0.1:7448".into())
        );
    }

    #[test]
    fn a_browser_cannot_reach_a_bare_or_plain_address() {
        assert!(read("10.0.0.2:7447").unwrap_err().contains("wss://"));
        assert!(
            read("ws://devbox.example.com")
                .unwrap_err()
                .contains("wss://")
        );
        assert!(read("").is_err());
        assert!(read("herder://pair?x=1").is_err());
    }

    #[test]
    fn an_address_signs_in_with_the_fingerprint_typed() {
        let pasted = read("wss://devbox.example.com").unwrap();
        assert!(pasted.needs_fingerprint());
        assert!(pasted.sign_in_targets("nope").is_err());
        let upper = FP.to_ascii_uppercase();
        let targets = pasted.sign_in_targets(&upper).unwrap();
        assert_eq!(targets[0].hosts, ["wss://devbox.example.com"]);
        assert_eq!(targets[0].fingerprint, FP);
    }

    #[test]
    fn links_name_their_machines() {
        let own = read(&format!(
            "herder://own?host=wss%3A%2F%2Fa.example.com&fp={FP}&code=ABC-DEF&name=devbox"
        ))
        .unwrap();
        let Pasted::Own(uri) = &own else {
            panic!("not an own link: {own:?}")
        };
        assert_eq!(uri.code, "ABC-DEF");
        assert!(!own.needs_fingerprint());
        assert_eq!(own.sign_in_targets("").unwrap()[0].fingerprint, FP);

        let login = read(&format!(
            "herder://login?host=wss%3A%2F%2Fa&fp={FP}&code=ABC-DEF"
        ))
        .unwrap();
        assert!(matches!(login, Pasted::Login(_)));
    }

    #[test]
    fn an_invite_link_reads_each_machine() {
        let pasted = read(&format!(
            "herder://invite?by=Tomas&role=member&host=wss%3A%2F%2Fa&fp={FP}&invite=t1&name=devbox\
             &host=wss%3A%2F%2Fb&fp={FP}&invite=t2"
        ))
        .unwrap();
        let Pasted::Invite(invite) = &pasted else {
            panic!("not an invite: {pasted:?}")
        };
        assert_eq!(invite.by.as_deref(), Some("Tomas"));
        assert!(!invite.owner);
        assert_eq!(invite.machines.len(), 2);
        assert_eq!(invite.machines[0].name.as_deref(), Some("devbox"));
        assert_eq!(invite.machines[1].invite, "t2");
        assert_eq!(pasted.sign_in_targets("").unwrap().len(), 2);
        assert!(read("herder://invite?host=a&invite=t").is_err());
    }
}
