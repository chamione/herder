//! `schedule`: an agent creates, lists, changes and deletes the scheduled jobs of its host's
//! hub, as the person it acts for (`docs/specs/scheduled-jobs.md`, Creating and seeing jobs).
//!
//! Each action is one schedule command, run through the daemon's [`Control`] so the person's
//! role here authorizes it and the hub's authorizes it again. `edit` reads the job first and
//! changes only the fields given, as `edit_schedule` replaces the whole job.

use std::sync::Arc;

use herder_protocol::{
    CommandResult, ErrorInfo, ProjectId, ScheduleCommandBody, ScheduleSpec, ScheduleTime,
    SessionId, UserId,
};
use herder_tasktools::{ErrorCode, ScheduleAction, ScheduleInput, ScheduleOutput, ToolError};

use super::SessionManager;
use super::tasks::tool_error;
use crate::mcp::Control;

impl SessionManager {
    /// `schedule` of `caller`.
    pub(super) async fn schedule(
        &self,
        caller: SessionId,
        input: ScheduleInput,
    ) -> Result<ScheduleOutput, ToolError> {
        check_fields(&input)?;
        let control = self.control()?;
        let user_id = self.acts_for(caller.clone()).await?;
        let hub = Hub {
            control: Arc::clone(&control),
            caller: caller.clone(),
            user_id,
        };
        let schedule_id = || {
            input.schedule_id.clone().ok_or_else(|| {
                invalid(
                    "this action takes the job's `schedule_id`; `list` shows every job with \
                     its id",
                )
            })
        };
        match input.action {
            ScheduleAction::Create => {
                let spec = self.new_spec(&control, &caller, input).await?;
                hub.run(ScheduleCommandBody::AddSchedule { spec }).await
            }
            ScheduleAction::List => hub.run(ScheduleCommandBody::ListSchedules).await,
            ScheduleAction::Show => {
                let schedule_id = schedule_id()?;
                hub.run(ScheduleCommandBody::GetSchedule { schedule_id })
                    .await
            }
            ScheduleAction::Edit => {
                let schedule_id = schedule_id()?;
                let current = hub
                    .run(ScheduleCommandBody::GetSchedule {
                        schedule_id: schedule_id.clone(),
                    })
                    .await?;
                let ScheduleOutput::Schedule { schedule, .. } = current else {
                    return Err(ToolError::new(
                        ErrorCode::Internal,
                        "the hub answered `get_schedule` with something else",
                    ));
                };
                let spec = edited(schedule.schedule.spec, input)?;
                hub.run(ScheduleCommandBody::EditSchedule { schedule_id, spec })
                    .await
            }
            ScheduleAction::Pause | ScheduleAction::Resume => {
                let schedule_id = schedule_id()?;
                let paused = input.action == ScheduleAction::Pause;
                hub.run(ScheduleCommandBody::PauseSchedule {
                    schedule_id,
                    paused,
                })
                .await
            }
            ScheduleAction::Run => {
                let schedule_id = schedule_id()?;
                hub.run(ScheduleCommandBody::RunSchedule { schedule_id })
                    .await
            }
            ScheduleAction::Delete => {
                let schedule_id = schedule_id()?;
                hub.command(ScheduleCommandBody::DeleteSchedule {
                    schedule_id: schedule_id.clone(),
                })
                .await?;
                Ok(ScheduleOutput::Deleted { schedule_id })
            }
        }
    }

    /// The job `create` asks for, with what it leaves out defaulted: this machine's timezone
    /// and `caller`'s project.
    async fn new_spec(
        &self,
        control: &Arc<dyn Control>,
        caller: &SessionId,
        input: ScheduleInput,
    ) -> Result<ScheduleSpec, ToolError> {
        let when = when(input.cron, input.at)?
            .ok_or_else(|| invalid("`create` takes `cron`, or `at` for a job that runs once"))?;
        let (Some(name), Some(prompt)) = (input.name, input.prompt) else {
            return Err(invalid("`create` takes the job's `name` and `prompt`"));
        };
        let project_id = match input.project_id {
            Some(project_id) => project_id,
            None => project_of(control, caller).await?,
        };
        Ok(ScheduleSpec {
            name,
            prompt,
            when,
            timezone: input.timezone.unwrap_or_else(host_timezone),
            project_id,
            provider: input.provider,
            model: input.model,
            needs: input.needs.unwrap_or_default(),
            deadline_secs: input
                .deadline_secs
                .unwrap_or(herder_protocol::DEFAULT_SCHEDULE_DEADLINE_SECS),
        })
    }
}

/// The hub, as the person an agent acts for reaches it.
struct Hub {
    control: Arc<dyn Control>,
    caller: SessionId,
    user_id: UserId,
}

impl Hub {
    /// What the hub answers `command`.
    async fn command(&self, command: ScheduleCommandBody) -> Result<CommandResult, ToolError> {
        self.control
            .schedule(self.caller.clone(), self.user_id.clone(), command)
            .await
            .map_err(schedule_error)
    }

    /// What the hub answers `command`, which answers with jobs or a run, as the tool's result.
    async fn run(&self, command: ScheduleCommandBody) -> Result<ScheduleOutput, ToolError> {
        match self.command(command).await? {
            CommandResult::Schedules { schedules } => Ok(ScheduleOutput::Schedules { schedules }),
            CommandResult::Schedule { schedule, runs } => {
                Ok(ScheduleOutput::Schedule { schedule, runs })
            }
            CommandResult::ScheduleRun { run } => Ok(ScheduleOutput::Run { run }),
            _ => Err(ToolError::new(
                ErrorCode::Internal,
                "the hub answered a schedule command with something else",
            )),
        }
    }
}

/// A schedule command's failure as the agent gets it: a host without a reachable hub is
/// `unavailable`, and the hub's refusal of a cron expression, timezone or empty field is the
/// agent's to fix.
fn schedule_error(error: ErrorInfo) -> ToolError {
    use herder_protocol::ErrorCode as Command;
    match error.code {
        Command::Unsupported => ToolError::new(ErrorCode::Unavailable, error.message),
        Command::BadRequest => ToolError::new(ErrorCode::InvalidArguments, error.message),
        _ => tool_error(error),
    }
}

/// Refuses fields the action does not take, so a mistaken call does not pass for a done one.
fn check_fields(input: &ScheduleInput) -> Result<(), ToolError> {
    let job = input.name.is_some()
        || input.prompt.is_some()
        || input.cron.is_some()
        || input.at.is_some()
        || input.timezone.is_some()
        || input.project_id.is_some()
        || input.provider.is_some()
        || input.model.is_some()
        || input.needs.is_some()
        || input.deadline_secs.is_some();
    let takes_job = matches!(input.action, ScheduleAction::Create | ScheduleAction::Edit);
    if job && !takes_job {
        return Err(invalid(
            "only `create` and `edit` take the job's fields; this action takes `schedule_id` \
             alone",
        ));
    }
    if input.schedule_id.is_some()
        && matches!(input.action, ScheduleAction::Create | ScheduleAction::List)
    {
        return Err(invalid(
            "`create` and `list` take no `schedule_id`; to change a job, use `edit`",
        ));
    }
    Ok(())
}

/// When a job fires, from `cron` or `at`; `None` when neither is given.
fn when(
    cron: Option<String>,
    at: Option<herder_protocol::Timestamp>,
) -> Result<Option<ScheduleTime>, ToolError> {
    match (cron, at) {
        (Some(_), Some(_)) => Err(invalid(
            "a job fires on `cron` or once `at` a time, not both",
        )),
        (Some(cron), None) => Ok(Some(ScheduleTime::Cron(cron))),
        (None, Some(at)) => Ok(Some(ScheduleTime::At(at))),
        (None, None) => Ok(None),
    }
}

/// `spec` with the fields `input` gives in place of its own.
fn edited(mut spec: ScheduleSpec, input: ScheduleInput) -> Result<ScheduleSpec, ToolError> {
    if let Some(when) = when(input.cron, input.at)? {
        spec.when = when;
    }
    if let Some(name) = input.name {
        spec.name = name;
    }
    if let Some(prompt) = input.prompt {
        spec.prompt = prompt;
    }
    if let Some(timezone) = input.timezone {
        spec.timezone = timezone;
    }
    if let Some(project_id) = input.project_id {
        spec.project_id = project_id;
    }
    if let Some(provider) = input.provider {
        spec.provider = Some(provider);
    }
    if let Some(model) = input.model {
        spec.model = Some(model);
    }
    if let Some(needs) = input.needs {
        spec.needs = needs;
    }
    if let Some(deadline_secs) = input.deadline_secs {
        spec.deadline_secs = deadline_secs;
    }
    Ok(spec)
}

/// The project of `caller`, for a job that names none.
async fn project_of(
    control: &Arc<dyn Control>,
    caller: &SessionId,
) -> Result<ProjectId, ToolError> {
    let overview = control.overview().await.map_err(tool_error)?;
    overview
        .sessions
        .into_iter()
        .find(|session| &session.session_id == caller)
        .and_then(|session| session.project_id)
        .ok_or_else(|| {
            invalid(
                "your session has no project, so name the job's `project_id`; `overview` lists \
                 the projects",
            )
        })
}

/// This machine's IANA timezone, which a job that names none is read in: the creator's, as
/// far as this host knows them. `UTC` when the system's has no IANA name.
fn host_timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorCode::InvalidArguments, message)
}

#[cfg(test)]
mod tests {
    use herder_protocol::{Need, Provider, ScheduleId};

    use super::*;

    fn input(action: ScheduleAction) -> ScheduleInput {
        ScheduleInput {
            action,
            schedule_id: None,
            name: None,
            prompt: None,
            cron: None,
            at: None,
            timezone: None,
            project_id: None,
            provider: None,
            model: None,
            needs: None,
            deadline_secs: None,
        }
    }

    fn spec() -> ScheduleSpec {
        ScheduleSpec {
            name: "Nightly fixes".into(),
            prompt: "Fix things.".into(),
            when: ScheduleTime::Cron("0 3 * * *".into()),
            timezone: "Europe/Vilnius".into(),
            project_id: ProjectId::new("github.com/herder-sh/herder"),
            provider: None,
            model: None,
            needs: Vec::new(),
            deadline_secs: 3600,
        }
    }

    #[test]
    fn an_edit_changes_only_the_fields_given() {
        let at: herder_protocol::Timestamp = "2027-01-15T07:30:00Z".parse().unwrap();
        let changed = edited(
            spec(),
            ScheduleInput {
                at: Some(at),
                provider: Some(Provider::Codex),
                needs: Some(vec![Need::Macos]),
                ..input(ScheduleAction::Edit)
            },
        )
        .unwrap();
        assert_eq!(
            changed,
            ScheduleSpec {
                when: ScheduleTime::At(at),
                provider: Some(Provider::Codex),
                needs: vec![Need::Macos],
                ..spec()
            }
        );
        assert_eq!(edited(spec(), input(ScheduleAction::Edit)).unwrap(), spec());
        let both = ScheduleInput {
            cron: Some("0 4 * * *".into()),
            at: Some(at),
            ..input(ScheduleAction::Edit)
        };
        assert_eq!(
            edited(spec(), both).unwrap_err().code,
            ErrorCode::InvalidArguments
        );
    }

    #[test]
    fn an_action_takes_only_its_own_fields() {
        let named = |action| ScheduleInput {
            name: Some("Nightly".into()),
            ..input(action)
        };
        assert!(check_fields(&named(ScheduleAction::Create)).is_ok());
        assert!(check_fields(&named(ScheduleAction::Edit)).is_ok());
        for action in [
            ScheduleAction::List,
            ScheduleAction::Show,
            ScheduleAction::Pause,
            ScheduleAction::Resume,
            ScheduleAction::Run,
            ScheduleAction::Delete,
        ] {
            assert!(check_fields(&named(action)).is_err(), "{action:?}");
        }
        let with_id = ScheduleInput {
            schedule_id: Some(ScheduleId::new("01J9JOB")),
            ..input(ScheduleAction::List)
        };
        assert!(check_fields(&with_id).is_err());
    }

    #[test]
    fn a_job_without_a_timezone_is_read_in_this_machines() {
        assert!(!host_timezone().is_empty());
    }
}
