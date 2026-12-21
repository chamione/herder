//! Schedule commands a host carries for one of its people (`HostMessage::ScheduleCommand`),
//! from an agent's `schedule` tool: a host's own device is never an owner on the hub, so this
//! is how a session changes jobs, as the person who prompted it. Personal agent commands are
//! carried and authorized the same way ([`authorize_carried`]).
//!
//! The hub takes one only from a host its owner owns, as the host's latest facts say, and
//! authorizes it as it would the person's own client; the fleet then applies it as it
//! does for that client.

use herder_protocol::{
    CommandBody, CommandResult, ErrorCode, ErrorInfo, PersonId, Role, ScheduleCommand,
    ScheduleCommandOutcome, ScheduleCommandResult, UserId,
};

use super::Shared;
use crate::auth;

/// The hub's answer to `command` from a host whose latest facts name `owners` as its owners.
pub(super) async fn answer(
    shared: &Shared,
    owners: &[PersonId],
    command: ScheduleCommand,
) -> ScheduleCommandResult {
    let ScheduleCommand {
        request_id,
        person,
        command,
    } = command;
    let outcome = match run(shared, owners, &person, command.into()).await {
        Ok(result) => ScheduleCommandOutcome::from_result(result).unwrap_or_else(|| {
            rejected(
                ErrorCode::Internal,
                "the hub answered a schedule command with something else",
            )
        }),
        Err(error) => ScheduleCommandOutcome::Rejected { error },
    };
    ScheduleCommandResult {
        request_id,
        outcome,
    }
}

async fn run(
    shared: &Shared,
    owners: &[PersonId],
    person: &PersonId,
    command: CommandBody,
) -> Result<CommandResult, ErrorInfo> {
    let user_id = authorize_carried(shared, owners, person, &command, "schedule commands")?;
    shared.fleet.schedule_command(&user_id, command).await
}

/// Authorizes `command`, carried by a host whose latest facts name `owners`, for `person`: the
/// host must be one of the hub owner's machines, and the person on the hub with a role that
/// may run it, as from their own client. `what` names the commands, for the refusal.
pub(super) fn authorize_carried(
    shared: &Shared,
    owners: &[PersonId],
    person: &PersonId,
    command: &CommandBody,
    what: &str,
) -> Result<UserId, ErrorInfo> {
    let owner_of =
        |person: &PersonId| shared.auth.role(&UserId::new(person.as_str())) == Some(Role::Owner);
    if !owners.iter().any(owner_of) {
        return Err(forbidden(&format!(
            "this machine is not one of the hub owner's machines, so it carries no {what}"
        )));
    }
    let user_id = UserId::new(person.as_str());
    let Some(role) = shared.auth.role(&user_id) else {
        return Err(forbidden(
            "the person who prompted this session is not on the hub; an owner invites them",
        ));
    };
    auth::authorize(role, command)?;
    Ok(user_id)
}

fn forbidden(message: &str) -> ErrorInfo {
    ErrorInfo {
        code: ErrorCode::Forbidden,
        message: message.into(),
    }
}

fn rejected(code: ErrorCode, message: &str) -> ScheduleCommandOutcome {
    ScheduleCommandOutcome::Rejected {
        error: ErrorInfo {
            code,
            message: message.into(),
        },
    }
}
