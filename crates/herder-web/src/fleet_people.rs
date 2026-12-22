//! The fleet's people, as the web app asks and changes them: each machine's list, and every
//! change, signed with the person's passkey over a fresh challenge from the machine it goes to,
//! as the Mac app's `FleetPeople` does.

use std::collections::BTreeMap;

use futures_util::future::join_all;
use herder_client_core::{ConnectionState, Error, Machine};
use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, HostId, PasskeyAssertion, PasskeyChallenge,
    PasskeyCreation, PasskeyKey, PersonCard, PersonId, PersonInfo, PersonPasskey, Role, Timestamp,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::app::Ctx;
use crate::people::{self, Column, Device, Directory, Minted, People, Person};
use crate::sign_in::describe;

/// What the machines said of their people, for a page to draw.
#[derive(Clone, Copy)]
pub struct FleetPeople {
    /// Each connected machine's people.
    pub people: RwSignal<People>,
    /// Why a machine did not list its people.
    pub failures: RwSignal<BTreeMap<HostId, String>>,
}

impl FleetPeople {
    /// Asks the connected machines now, and again whenever which are connected changes.
    pub fn follow(ctx: &Ctx) -> Self {
        let this = Self {
            people: RwSignal::new(People::new()),
            failures: RwSignal::new(BTreeMap::new()),
        };
        let machines = ctx.machines;
        let connected = Memo::new(move |_| {
            machines.with(|machines| {
                machines
                    .iter()
                    .filter(|m| m.connection == ConnectionState::Connected)
                    .map(|m| m.host_id.clone())
                    .collect::<Vec<_>>()
            })
        });
        let ctx = ctx.clone();
        Effect::new(move |_| {
            connected.track();
            this.reload(&ctx);
        });
        this
    }

    /// Asks every connected machine at once.
    pub fn reload(self, ctx: &Ctx) {
        let ctx = ctx.clone();
        spawn_local(async move {
            let (people, failures) = list(&ctx).await;
            self.people.try_set(people);
            self.failures.try_set(failures);
        });
    }

    /// The directory of the machines, once one listed its people.
    pub fn directory(self, machines: &[Machine]) -> Option<Directory> {
        self.people
            .with(|people| Directory::new(machines, people, &this_browser()))
    }
}

/// Every connected machine's people, and why each that did not list them failed.
pub async fn list(ctx: &Ctx) -> (People, BTreeMap<HostId, String>) {
    let hosts: Vec<HostId> = ctx
        .client
        .machines()
        .into_iter()
        .filter(|m| m.connection == ConnectionState::Connected)
        .map(|m| m.host_id)
        .collect();
    let answers = join_all(hosts.into_iter().map(|host| async move {
        let answer = ctx.client.send(host.clone(), CommandBody::ListPeople).await;
        (host, answer)
    }))
    .await;
    let (mut people, mut failures) = (People::new(), BTreeMap::new());
    for (host, answer) in answers {
        match answer {
            Ok(CommandResult::People { people: listed }) => {
                people.insert(host, listed);
            }
            Ok(_) => {
                failures.insert(host, "The machine did not list its people.".to_owned());
            }
            Err(err) => {
                failures.insert(host, describe(err));
            }
        }
    }
    (people, failures)
}

/// The name this browser gives itself in its client: "Firefox on Linux".
pub fn this_browser() -> String {
    let agent = web_sys::window()
        .and_then(|w| w.navigator().user_agent().ok())
        .unwrap_or_default();
    let browser = if agent.contains("Edg/") {
        "Edge"
    } else if agent.contains("Firefox/") {
        "Firefox"
    } else if agent.contains("Chrome/") || agent.contains("Chromium/") {
        "Chrome"
    } else if agent.contains("Safari/") {
        "Safari"
    } else {
        "A browser"
    };
    let system = if agent.contains("iPhone") || agent.contains("iPad") {
        "iOS"
    } else if agent.contains("Android") {
        "Android"
    } else if agent.contains("Mac OS X") {
        "macOS"
    } else if agent.contains("Windows") {
        "Windows"
    } else if agent.contains("Linux") {
        "Linux"
    } else {
        return browser.to_owned();
    };
    format!("{browser} on {system}")
}

/// A fresh challenge from `host`, and what a new passkey is made from when it offers one.
pub async fn challenge(
    ctx: &Ctx,
    host: &HostId,
) -> Result<(PasskeyChallenge, Option<PasskeyCreation>), String> {
    match ctx
        .client
        .send(host.clone(), CommandBody::PasskeyChallenge)
        .await
        .map_err(describe)?
    {
        CommandResult::PasskeyChallenge {
            challenge,
            registration,
        } => Ok((challenge, registration)),
        _ => Err("The machine did not send a challenge.".to_owned()),
    }
}

/// Your passkey's assertion over a fresh challenge from `host`.
pub async fn assertion(ctx: &Ctx, host: &HostId) -> Result<PasskeyAssertion, String> {
    let (challenge, _) = challenge(ctx, host).await?;
    ctx.passkeys.sign(challenge).await
}

/// Sends `body` to `host`, made by `make` from your passkey's assertion over its challenge.
async fn signed(
    ctx: &Ctx,
    host: &HostId,
    make: impl FnOnce(Box<PasskeyAssertion>) -> CommandBody,
) -> Result<CommandResult, String> {
    let assertion = assertion(ctx, host).await?;
    ctx.client
        .send(host.clone(), make(Box::new(assertion)))
        .await
        .map_err(describe)
}

/// Who `person` is, as a machine that knows them lists them, to introduce them to another.
fn card(people: &People, person: &PersonId) -> Option<PersonCard> {
    people
        .values()
        .flatten()
        .find(|p| &p.person_id == person && !p.passkeys.is_empty())
        .map(|p| PersonCard {
            name: p.name.clone(),
            passkeys: p.passkeys.clone(),
        })
}

/// Gives `person` `role` on `hosts`, adding them where a machine does not know them yet, or
/// takes their access there away for no role.
pub async fn set_role(
    ctx: &Ctx,
    people: &People,
    person: &Person,
    role: Option<Role>,
    hosts: &[Column],
) -> Result<(), String> {
    let card = card(people, &person.id);
    for host in hosts {
        let known = people
            .get(&host.id)
            .and_then(|listed| listed.iter().find(|p| p.person_id == person.id));
        match role {
            Some(role) => {
                if known.is_some_and(|k| k.role == role) {
                    continue;
                }
                if known.is_none() && card.is_none() {
                    return Err(format!(
                        "{} has no passkey {} could check.",
                        person.name, host.name
                    ));
                }
                let introduce = if known.is_none() { card.clone() } else { None };
                signed(ctx, &host.id, |assertion| CommandBody::SetPersonRole {
                    person_id: person.id.clone(),
                    role,
                    person: introduce,
                    assertion,
                })
                .await?;
            }
            None if known.is_some() => {
                signed(ctx, &host.id, |assertion| CommandBody::RevokePerson {
                    person_id: person.id.clone(),
                    assertion,
                })
                .await?;
            }
            None => {}
        }
    }
    Ok(())
}

/// Signs `device` out of every machine it is on, or of `only`.
pub async fn sign_out(ctx: &Ctx, device: &Device, only: Option<&HostId>) -> Result<(), String> {
    for (host, ids) in &device.paired {
        if only.is_some_and(|only| only != host) {
            continue;
        }
        for id in ids {
            let assertion = assertion(ctx, host).await?;
            ctx.client
                .send(
                    host.clone(),
                    CommandBody::RevokeDevice {
                        device_id: id.clone(),
                        assertion: Some(Box::new(assertion)),
                    },
                )
                .await
                .map_err(describe)?;
        }
    }
    Ok(())
}

/// Turns `host` back on for `device`: the machine trusts the key your hub knows it by.
pub async fn trust(ctx: &Ctx, device: &Device, host: &HostId) -> Result<(), String> {
    let card = device
        .card
        .clone()
        .ok_or("Your hub doesn't know this device, so it can't be turned on here.")?;
    signed(ctx, host, |assertion| CommandBody::TrustDevice {
        device: card,
        assertion,
    })
    .await
    .map(drop)
}

/// Folds `person`, a duplicate of you, into you on every machine that lists you both with you
/// as owner. One assertion by their passkey signs every such machine's challenge.
pub async fn merge(
    ctx: &Ctx,
    people: &People,
    person: &Person,
    me: &PersonId,
) -> Result<(), String> {
    let hosts: Vec<HostId> = people
        .iter()
        .filter(|(_, listed)| {
            listed.iter().any(|p| p.person_id == person.id)
                && listed
                    .iter()
                    .any(|p| &p.person_id == me && p.role == Role::Owner)
        })
        .map(|(host, _)| host.clone())
        .collect();
    if hosts.is_empty() {
        return Err(format!("You own no machine that knows {}.", person.name));
    }
    let theirs: Vec<String> = people
        .values()
        .flatten()
        .filter(|p| p.person_id == person.id)
        .flat_map(|p| p.passkeys.iter().map(|k| k.credential_id.clone()))
        .collect();
    let mut challenges = Vec::new();
    for host in &hosts {
        challenges.push(challenge(ctx, host).await?.0);
    }
    let mut batch = people::batch(&challenges)?;
    batch.allow_credentials.clone_from(&theirs);
    let assertion = ctx.passkeys.sign(batch).await?;
    if !theirs.contains(&assertion.id) {
        return Err(format!(
            "That passkey is not {}'s; sign with the one they were made with.",
            person.name
        ));
    }
    let mut failures = Vec::new();
    for host in hosts {
        let body = CommandBody::MergePerson {
            from: person.id.clone(),
            assertion: Box::new(assertion.clone()),
        };
        if let Err(err) = ctx.client.send(host, body).await {
            failures.push(describe(err));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

/// Mints `machine`'s invite for `role`: the link reaches it at the addresses this browser
/// does first, then at the machine's own.
pub async fn mint(ctx: &Ctx, role: Role, machine: &Machine) -> Result<Minted, String> {
    let answer = signed(ctx, &machine.host_id, |assertion| CommandBody::Invite {
        role,
        assertion,
    })
    .await?;
    let CommandResult::Invite {
        invite,
        fingerprint,
        addresses,
        expires_at,
        ..
    } = answer
    else {
        return Err("The machine did not mint an invite.".to_owned());
    };
    let mut hosts: Vec<String> = Vec::new();
    let reached = machine.address.iter().chain(&machine.addresses);
    for address in reached.filter(|a| a.starts_with("wss://") || a.starts_with("ws://")) {
        if !hosts.contains(address) {
            hosts.push(address.clone());
        }
    }
    for address in addresses {
        if !hosts.contains(&address) {
            hosts.push(address);
        }
    }
    Ok(Minted {
        hosts,
        fingerprint,
        invite,
        name: machine.name.clone(),
        expires_at: Some(expires_at),
    })
}

/// Makes a new passkey on `host`, approved by yours: what the machine lists for it.
pub async fn make_passkey(
    ctx: &Ctx,
    host: &HostId,
    me: &PersonId,
    name: &str,
) -> Result<PasskeyKey, String> {
    let (challenge, creation) = challenge(ctx, host).await?;
    let creation = creation.ok_or("The machine sent nothing to make a passkey from.")?;
    let assertion = ctx.passkeys.sign(challenge).await?;
    let registration = ctx.passkeys.create(creation, name.to_owned()).await?;
    let id = registration.id.clone();
    ctx.client
        .send(
            host.clone(),
            CommandBody::AddPasskey {
                passkey: Box::new(PersonPasskey::Register { registration }),
                assertion: Box::new(assertion),
            },
        )
        .await
        .map_err(describe)?;
    let listed = ctx
        .client
        .send(host.clone(), CommandBody::ListPeople)
        .await
        .map_err(describe)?;
    let CommandResult::People { people } = listed else {
        return Err("The machine did not list the new passkey.".to_owned());
    };
    people
        .into_iter()
        .filter(|p| &p.person_id == me)
        .flat_map(|p| p.passkeys)
        .find(|k| k.credential_id == id)
        .ok_or_else(|| "The machine did not list the new passkey.".to_owned())
}

/// Introduces the new passkey `key` to `host`, signed by it and by yours; one the machine has
/// already counts as added.
pub async fn spread_passkey(
    ctx: &Ctx,
    host: &HostId,
    me: &PersonId,
    key: &PasskeyKey,
) -> Result<(), String> {
    let (mut challenge, _) = challenge(ctx, host).await?;
    let assertion = ctx.passkeys.sign(challenge.clone()).await?;
    challenge.allow_credentials = vec![key.credential_id.clone()];
    let by_key = ctx.passkeys.sign(challenge).await?;
    let body = CommandBody::AddPasskey {
        passkey: Box::new(PersonPasskey::Existing {
            person_id: me.clone(),
            key: key.clone(),
            assertion: by_key,
        }),
        assertion: Box::new(assertion),
    };
    match ctx.client.send(host.clone(), body).await {
        Ok(_) => Ok(()),
        Err(Error::Rejected { info }) if info.code == ErrorCode::Conflict => Ok(()),
        Err(err) => Err(describe(err)),
    }
}

/// Removes `passkey` from every machine that knows it, but those that know you by it alone.
pub async fn remove_passkey(ctx: &Ctx, passkey: &people::Passkey) -> Result<(), String> {
    let mut failures = Vec::new();
    for column in passkey
        .machines
        .iter()
        .filter(|c| !passkey.only.contains(c))
    {
        let removed = signed(ctx, &column.id, |assertion| CommandBody::RemovePasskey {
            credential_id: passkey.id().to_owned(),
            assertion,
        })
        .await;
        if let Err(err) = removed {
            failures.push(format!("{}: {err}", column.name));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

/// Signs in the terminal waiting with `code` on `host` as you.
pub async fn approve_login(ctx: &Ctx, host: &HostId, code: &str) -> Result<(), String> {
    signed(ctx, host, |assertion| CommandBody::ApproveLogin {
        code: code.to_owned(),
        assertion,
    })
    .await
    .map(drop)
}

/// A browser waiting to sign in to a hub's web hostname, as the hub describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserRequest {
    pub host: HostId,
    pub hostname: String,
    /// "Safari on macOS".
    pub client: String,
    pub code: String,
    pub expires_at: Timestamp,
}

/// The browser waiting with `code` on one of your hubs: on `hostname` when its link names one.
pub async fn browser_request(
    ctx: &Ctx,
    code: &str,
    hostname: Option<&str>,
) -> Result<BrowserRequest, String> {
    for machine in ctx.client.machines() {
        if machine.connection != ConnectionState::Connected {
            continue;
        }
        let answer = ctx
            .client
            .send(
                machine.host_id.clone(),
                CommandBody::InspectBrowserLogin {
                    code: code.to_owned(),
                },
            )
            .await;
        if let Ok(CommandResult::BrowserLoginRequest {
            hostname: name,
            client,
            expires_at,
        }) = answer
            && hostname.is_none_or(|h| h == name)
        {
            return Ok(BrowserRequest {
                host: machine.host_id,
                hostname: name,
                client,
                code: code.to_owned(),
                expires_at,
            });
        }
    }
    Err(format!(
        "No hub of yours has a browser waiting with {}. Check the code, or start again in the \
         browser.",
        people::halves(code)
    ))
}

/// Signs the browser of `request` in as you.
pub async fn approve_browser(ctx: &Ctx, request: &BrowserRequest) -> Result<(), String> {
    signed(ctx, &request.host, |assertion| {
        CommandBody::ApproveBrowserLogin {
            code: request.code.clone(),
            hostname: request.hostname.clone(),
            expires_at: request.expires_at,
            assertion,
        }
    })
    .await
    .map(drop)
}

/// Approves `request_id`, one of a machine's requests of a device of yours with no passkey.
pub async fn approve_action(ctx: &Ctx, host: &HostId, request_id: &str) -> Result<(), String> {
    signed(ctx, host, |assertion| CommandBody::ApproveAction {
        request_id: request_id.to_owned(),
        assertion,
    })
    .await
    .map(drop)
}

/// Refuses `request_id`.
pub async fn refuse_action(ctx: &Ctx, host: &HostId, request_id: &str) -> Result<(), String> {
    ctx.client
        .refuse_action(host.clone(), request_id.to_owned())
        .await
        .map_err(describe)
}

/// You, as the machines this browser is on list you with your passkeys, when one does.
pub fn known(people: &People, me: Option<&PersonId>) -> Option<PersonInfo> {
    let me = me?;
    people
        .values()
        .flatten()
        .find(|p| &p.person_id == me && !p.passkeys.is_empty())
        .cloned()
}
