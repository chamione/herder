//! Signing this browser in to machines: with a passkey, with a code another device approves,
//! by claiming a fresh daemon, or by accepting an invite. Each saves the machines it signs in
//! to in the browser's profile, which the window then lists.

use herder_client_core::{Error, FleetMachine};
use herder_protocol::{
    CommandBody, CommandResult, NewPerson, PersonPasskey, SignIn, SignInRefusal, Timestamp,
};

use crate::app::Ctx;
use crate::paste::InviteLink;

/// Signs in to each of `targets` not signed in to yet with a passkey, one of `passkeys` when
/// a fleet link names them. A hub's assertion also signs the browser in to the hosts behind
/// it. Fails when none signs in, with the first reason.
pub async fn with_passkey(
    ctx: &Ctx,
    targets: Vec<FleetMachine>,
    passkeys: Vec<String>,
) -> Result<(), String> {
    let mut first_failure = None;
    let mut signed_in = false;
    for target in targets {
        if known(ctx, &target) {
            signed_in = true;
            continue;
        }
        let result = async {
            let pending = ctx
                .client
                .sign_in_shared(target, passkeys.clone())
                .await
                .map_err(describe)?;
            let assertion = ctx.passkeys.sign(pending.challenge_with_hosts()).await?;
            pending
                .finish(SignIn::Passkey { assertion })
                .await
                .map_err(describe)
        }
        .await;
        match result {
            Ok(_) => signed_in = true,
            Err(err) => {
                first_failure.get_or_insert(err);
            }
        }
    }
    match (signed_in, first_failure) {
        (false, Some(err)) => Err(err),
        _ => Ok(()),
    }
}

/// Signs in to `target` with a login code: `shown` gets the code and when it expires, to
/// show until another device of the person approves it.
pub async fn with_code(
    ctx: &Ctx,
    target: FleetMachine,
    shown: impl FnOnce(String, Timestamp) + Send + 'static,
) -> Result<(), String> {
    ctx.client
        .log_in(target, move |code, expires| shown(code.to_owned(), expires))
        .await
        .map(drop)
        .map_err(describe)
}

/// Claims the fresh daemon at `target` with its `code`, as `name` with a new passkey.
pub async fn claim(
    ctx: &Ctx,
    target: FleetMachine,
    code: String,
    name: String,
) -> Result<(), String> {
    let pending = ctx
        .client
        .sign_in(target.hosts, target.fingerprint, Vec::new())
        .await
        .map_err(describe)?;
    let creation = pending
        .registration()
        .ok_or("This machine has an owner already: sign in instead.")?;
    let registration = ctx.passkeys.create(creation, name.clone()).await?;
    let person = NewPerson {
        name,
        passkey: PersonPasskey::Register { registration },
    };
    pending
        .finish(SignIn::ClaimOwnership {
            code,
            person,
            devices: Vec::new(),
        })
        .await
        .map(drop)
        .map_err(describe)
}

/// Joins every machine of `invite` as `name`: the first with a new passkey, the rest with
/// that same passkey, as the first machine lists it.
pub async fn join(ctx: &Ctx, invite: InviteLink, name: String) -> Result<(), String> {
    let mut me: Option<(herder_protocol::PersonInfo, herder_protocol::PasskeyKey)> = None;
    for machine in invite.machines {
        let pending = ctx
            .client
            .sign_in(machine.hosts, machine.fingerprint, Vec::new())
            .await
            .map_err(describe)?;
        let person = match &me {
            None => {
                let creation = pending
                    .registration()
                    .ok_or("The machine did not offer to make a passkey.")?;
                let registration = ctx.passkeys.create(creation, name.clone()).await?;
                let id = registration.id.clone();
                let joined = pending
                    .finish(SignIn::AcceptInvite {
                        invite: machine.invite,
                        person: NewPerson {
                            name: name.clone(),
                            passkey: PersonPasskey::Register { registration },
                        },
                    })
                    .await
                    .map_err(describe)?;
                // The others take you by the new passkey's public key, as this one lists it.
                let people = ctx
                    .client
                    .send(joined.host_id, CommandBody::ListPeople)
                    .await
                    .map_err(describe)?;
                let CommandResult::People { people } = people else {
                    return Err("The machine did not list its people.".to_owned());
                };
                me = people.into_iter().find_map(|person| {
                    let key = person
                        .passkeys
                        .iter()
                        .find(|key| key.credential_id == id)?
                        .clone();
                    Some((person, key))
                });
                continue;
            }
            Some((person, key)) => {
                let assertion = ctx.passkeys.sign(pending.challenge()).await?;
                NewPerson {
                    name: person.name.clone(),
                    passkey: PersonPasskey::Existing {
                        person_id: person.person_id.clone(),
                        key: key.clone(),
                        assertion,
                    },
                }
            }
        };
        pending
            .finish(SignIn::AcceptInvite {
                invite: machine.invite,
                person,
            })
            .await
            .map_err(describe)?;
    }
    Ok(())
}

/// Whether the browser is signed in to `target` already, by its fingerprint.
fn known(ctx: &Ctx, target: &FleetMachine) -> bool {
    ctx.client
        .machines()
        .iter()
        .any(|machine| machine.fingerprint == target.fingerprint)
}

/// What went wrong, in words that say what to do.
fn describe(err: Error) -> String {
    match err {
        Error::SignInRefused { refusal, .. } => match refusal {
            SignInRefusal::OtherPasskey { passkeys } => {
                let labels: Vec<String> = passkeys.into_iter().map(|key| key.label).collect();
                format!(
                    "This machine knows you by another passkey ({}). Sign in with that one.",
                    labels.join(", ")
                )
            }
            SignInRefusal::UnknownPerson { owners } if !owners.is_empty() => format!(
                "This machine doesn't know you yet. Ask {} to invite you.",
                owners.join(" or ")
            ),
            SignInRefusal::UnknownPerson { .. } => {
                "This machine doesn't know you yet. Ask its owner to invite you.".to_owned()
            }
            SignInRefusal::UserNotVerified => "The passkey didn't verify you. Try again, and \
                 confirm with your fingerprint, face or PIN."
                .to_owned(),
        },
        Error::Unreachable { message } => format!("Can't reach the machine: {message}"),
        other => other.to_string(),
    }
}
