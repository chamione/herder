//! `herder schedule`: scheduled jobs on a hub, from a terminal (`docs/specs/scheduled-jobs.md`).
//!
//! Like `herder session`, every command connects through the client profile and never asks
//! anything interactively; `--machine` names the hub when more than one machine is paired.
//! `add` and `edit` read the job's prompt from `--prompt`, or from stdin.

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use herder_protocol::{
    CommandBody, CommandResult, DEFAULT_SCHEDULE_DEADLINE_SECS, Need, ProjectId, Provider,
    ScheduleId, ScheduleRun, ScheduleSpec, ScheduleSummary, ScheduleTime, Timestamp,
};
use serde::Serialize;

use crate::session::{self, Cli};

#[derive(clap::Args)]
pub struct Args {
    /// The hub, by name or host id [default: the only paired machine].
    #[arg(long, global = true, value_name = "NAME")]
    machine: Option<String>,
    /// Print JSON on stdout instead of text.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Schedule a job: an agent runs its prompt on the project, once or on a cron schedule, on
    /// one of the machines ticked in the hub's Scheduled jobs integration. Prints its id.
    Add {
        /// The job's name.
        #[arg(long)]
        name: String,
        /// The project each run works on, by id, in a fresh worktree of its default branch.
        #[arg(long, value_name = "PROJECT")]
        project: String,
        #[command(flatten)]
        when: When,
        #[command(flatten)]
        options: Options,
    },
    /// List the hub's jobs with their next fire and latest run.
    List,
    /// Show a job with its run history.
    Show {
        /// The job, by id or name.
        job: String,
    },
    /// Change a job; what is not given stays as it is.
    Edit {
        /// The job, by id or name.
        job: String,
        /// A new name.
        #[arg(long)]
        name: Option<String>,
        /// A new project, by id.
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
        #[command(flatten)]
        when: EditWhen,
        #[command(flatten)]
        options: Options,
    },
    /// Stop a job firing until it is resumed.
    Pause {
        /// The job, by id or name.
        job: String,
    },
    /// Let a paused job fire again; the fires it missed while paused are not caught up.
    Resume {
        /// The job, by id or name.
        job: String,
    },
    /// Run a job now, paused or not; skipped while its previous run is active.
    Run {
        /// The job, by id or name.
        job: String,
    },
    /// Delete a job and its run history; a run already started carries on.
    Rm {
        /// The job, by id or name.
        job: String,
    },
}

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct When {
    /// A 5-field cron expression, read in the job's timezone, such as "0 3 * * *".
    #[arg(long, value_name = "EXPR")]
    cron: Option<String>,
    /// Once, at this time: RFC 3339, or a date and time in the job's timezone, such as
    /// "2027-01-15 09:30".
    #[arg(long, value_name = "TIME")]
    at: Option<String>,
}

#[derive(clap::Args)]
#[group(required = false, multiple = false)]
struct EditWhen {
    /// A new cron expression.
    #[arg(long, value_name = "EXPR")]
    cron: Option<String>,
    /// A new one-shot time.
    #[arg(long, value_name = "TIME")]
    at: Option<String>,
}

#[derive(clap::Args)]
struct Options {
    /// The prompt each run starts with [default: stdin].
    #[arg(long)]
    prompt: Option<String>,
    /// IANA timezone the schedule is read in [default: this machine's].
    #[arg(long, value_name = "TZ")]
    timezone: Option<String>,
    /// Provider each run uses [default: the project's].
    #[arg(long)]
    provider: Option<String>,
    /// Model each run uses [default: the provider's].
    #[arg(long)]
    model: Option<String>,
    /// What the machine that runs it must be or have, comma-separated.
    #[arg(long, value_enum, value_delimiter = ',')]
    needs: Option<Vec<NeedArg>>,
    /// How long a run waits for a machine before it is missed, such as "12h" [default: 12h].
    #[arg(long, value_name = "DURATION")]
    deadline: Option<String>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum NeedArg {
    /// A Mac.
    Macos,
    /// A Linux machine.
    Linux,
    /// A machine with Xcode.
    Xcode,
}

impl From<NeedArg> for Need {
    fn from(need: NeedArg) -> Self {
        match need {
            NeedArg::Macos => Need::Macos,
            NeedArg::Linux => Need::Linux,
            NeedArg::Xcode => Need::Xcode,
        }
    }
}

pub fn run(args: Args) -> Result<ExitCode> {
    // Read before connecting, so a prompt that cannot be read fails before anything changes.
    let stdin = match &args.command {
        Command::Add { options, .. } if options.prompt.is_none() => match session::read_stdin()? {
            Some(prompt) => Some(prompt),
            None => bail!("give the job's prompt with --prompt, or pipe it on stdin"),
        },
        Command::Edit { options, .. } if options.prompt.is_none() => session::read_stdin()?,
        _ => None,
    };
    let json = args.json;
    session::connected(args.machine.as_deref(), json, |cli| async move {
        run_command(&cli, args.command, stdin, json).await?;
        Ok(ExitCode::SUCCESS)
    })
}

async fn run_command(cli: &Cli, command: Command, stdin: Option<String>, json: bool) -> Result<()> {
    match command {
        Command::Add {
            name,
            project,
            when,
            mut options,
        } => {
            options.prompt = options.prompt.or(stdin);
            let timezone = options.timezone.clone().unwrap_or_else(local_timezone);
            let spec = ScheduleSpec {
                name,
                prompt: String::new(),
                when: schedule_time(when.cron, when.at.as_deref(), &timezone)?
                    .context("give --cron or --at")?,
                timezone,
                project_id: ProjectId::new(project),
                provider: None,
                model: None,
                needs: Vec::new(),
                deadline_secs: DEFAULT_SCHEDULE_DEADLINE_SECS,
            };
            let spec = apply(spec, options)?;
            let result = cli.send(CommandBody::AddSchedule { spec }).await?;
            let (schedule, _) = schedule_of(result)?;
            if json {
                print_json(&schedule)?;
            } else {
                println!("{}", schedule.schedule.schedule_id);
            }
        }
        Command::List => {
            let CommandResult::Schedules { schedules } =
                cli.send(CommandBody::ListSchedules).await?
            else {
                bail!("the hub did not list its jobs");
            };
            if json {
                print_json(&schedules)?;
            } else if schedules.is_empty() {
                println!("no scheduled jobs");
            } else {
                for job in &schedules {
                    println!("{}", line(job));
                }
            }
        }
        Command::Show { job } => {
            let schedule_id = resolve(cli, &job).await?;
            let (schedule, runs) =
                schedule_of(cli.send(CommandBody::GetSchedule { schedule_id }).await?)?;
            if json {
                print_json(&serde_json::json!({ "schedule": schedule, "runs": runs }))?;
            } else {
                print!("{}", details(&schedule, &runs));
            }
        }
        Command::Edit {
            job,
            name,
            project,
            when,
            mut options,
        } => {
            options.prompt = options.prompt.or(stdin);
            let schedule_id = resolve(cli, &job).await?;
            let (schedule, _) = schedule_of(
                cli.send(CommandBody::GetSchedule {
                    schedule_id: schedule_id.clone(),
                })
                .await?,
            )?;
            let mut spec = schedule.schedule.spec;
            if let Some(name) = name {
                spec.name = name;
            }
            if let Some(project) = project {
                spec.project_id = ProjectId::new(project);
            }
            let timezone = options.timezone.clone().unwrap_or(spec.timezone.clone());
            if let Some(when) = schedule_time(when.cron, when.at.as_deref(), &timezone)? {
                spec.when = when;
            }
            let spec = apply(spec, options)?;
            let result = cli
                .send(CommandBody::EditSchedule { schedule_id, spec })
                .await?;
            let (schedule, _) = schedule_of(result)?;
            print_job(&schedule, json)?;
        }
        Command::Pause { job } => pause(cli, &job, true, json).await?,
        Command::Resume { job } => pause(cli, &job, false, json).await?,
        Command::Run { job } => {
            let schedule_id = resolve(cli, &job).await?;
            let CommandResult::ScheduleRun { run } =
                cli.send(CommandBody::RunSchedule { schedule_id }).await?
            else {
                bail!("the hub fired no run");
            };
            if json {
                print_json(&run)?;
            } else {
                println!("{} {}", run.run_id, state(&run));
            }
        }
        Command::Rm { job } => {
            let schedule_id = resolve(cli, &job).await?;
            cli.send(CommandBody::DeleteSchedule { schedule_id })
                .await?;
            if !json {
                println!("the job is deleted");
            }
        }
    }
    Ok(())
}

async fn pause(cli: &Cli, job: &str, paused: bool, json: bool) -> Result<()> {
    let schedule_id = resolve(cli, job).await?;
    let result = cli
        .send(CommandBody::PauseSchedule {
            schedule_id,
            paused,
        })
        .await?;
    let (schedule, _) = schedule_of(result)?;
    print_job(&schedule, json)
}

fn print_job(schedule: &ScheduleSummary, json: bool) -> Result<()> {
    if json {
        print_json(schedule)
    } else {
        println!("{}", line(schedule));
        Ok(())
    }
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// The job `wanted` names, by id or name, among the hub's.
async fn resolve(cli: &Cli, wanted: &str) -> Result<ScheduleId> {
    let CommandResult::Schedules { schedules } = cli.send(CommandBody::ListSchedules).await? else {
        bail!("the hub did not list its jobs");
    };
    pick(&schedules, wanted)
}

fn pick(schedules: &[ScheduleSummary], wanted: &str) -> Result<ScheduleId> {
    if let Some(job) = schedules
        .iter()
        .find(|job| job.schedule.schedule_id.as_str() == wanted)
    {
        return Ok(job.schedule.schedule_id.clone());
    }
    let named: Vec<&ScheduleSummary> = schedules
        .iter()
        .filter(|job| job.schedule.spec.name == wanted)
        .collect();
    match named.as_slice() {
        [job] => Ok(job.schedule.schedule_id.clone()),
        [] => bail!("no scheduled job {wanted}; `herder schedule list` lists them"),
        _ => bail!("several jobs are named {wanted}; name one by its id"),
    }
}

fn schedule_of(result: CommandResult) -> Result<(ScheduleSummary, Vec<ScheduleRun>)> {
    match result {
        CommandResult::Schedule { schedule, runs } => Ok((*schedule, runs)),
        other => bail!("the hub did not answer with the job: {other:?}"),
    }
}

/// The time `cron` or `at` gives, `at` read in `timezone` unless it names its own offset;
/// `None` when neither is given.
fn schedule_time(
    cron: Option<String>,
    at: Option<&str>,
    timezone: &str,
) -> Result<Option<ScheduleTime>> {
    if let Some(cron) = cron {
        return Ok(Some(ScheduleTime::Cron(cron)));
    }
    let Some(at) = at else {
        return Ok(None);
    };
    if let Ok(instant) = at.parse::<Timestamp>() {
        return Ok(Some(ScheduleTime::At(instant)));
    }
    let civil: jiff::civil::DateTime = at.parse().with_context(|| {
        format!("{at} is not a time: give RFC 3339, or a date and time such as 2027-01-15 09:30")
    })?;
    let zoned = civil
        .in_tz(timezone)
        .with_context(|| format!("cannot read {at} in {timezone}"))?;
    Ok(Some(ScheduleTime::At(zoned.timestamp())))
}

/// `spec` with what `options` give.
fn apply(mut spec: ScheduleSpec, options: Options) -> Result<ScheduleSpec> {
    if let Some(prompt) = options.prompt {
        spec.prompt = prompt;
    }
    if let Some(timezone) = options.timezone {
        spec.timezone = timezone;
    }
    if let Some(provider) = options.provider {
        spec.provider = Some(Provider::from(provider));
    }
    if let Some(model) = options.model {
        spec.model = Some(model);
    }
    if let Some(needs) = options.needs {
        spec.needs = needs.into_iter().map(Need::from).collect();
    }
    if let Some(deadline) = options.deadline {
        let duration: jiff::SignedDuration = deadline
            .parse()
            .with_context(|| format!("{deadline} is not a duration, such as 12h or 30m"))?;
        spec.deadline_secs = u64::try_from(duration.as_secs())
            .ok()
            .filter(|secs| *secs > 0)
            .context("a deadline is at least a second")?;
    }
    Ok(spec)
}

/// This machine's IANA timezone, UTC when it cannot tell.
fn local_timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

/// A job on one line: id, name, schedule, next fire and latest run.
fn line(job: &ScheduleSummary) -> String {
    let schedule = &job.schedule;
    let when = match &schedule.spec.when {
        ScheduleTime::Cron(cron) => format!("cron \"{cron}\" {}", schedule.spec.timezone),
        ScheduleTime::At(at) => format!("at {at}"),
    };
    let next = match (schedule.paused, job.next_fire) {
        (true, _) => "paused".to_owned(),
        (false, Some(next)) => format!("next {next}"),
        (false, None) => "no next fire".to_owned(),
    };
    let last = job.last_run.as_ref().map_or_else(
        || "never ran".to_owned(),
        |run| format!("last {}", state(run)),
    );
    format!(
        "{}  {}  {when}  {next}  {last}",
        schedule.schedule_id, schedule.spec.name
    )
}

/// A run's outcome as a word, with where it ran.
fn state(run: &ScheduleRun) -> String {
    let state = serde_json::to_value(run.state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    match &run.host_id {
        Some(host) => format!("{state} on {host}"),
        None => state,
    }
}

/// A job and its run history, as `show` prints them.
fn details(job: &ScheduleSummary, runs: &[ScheduleRun]) -> String {
    let mut text = format!("{}\nproject {}\n", line(job), job.schedule.spec.project_id);
    if !job.schedule.spec.needs.is_empty() {
        let needs: Vec<String> = job
            .schedule
            .spec
            .needs
            .iter()
            .filter_map(|need| serde_json::to_value(need).ok()?.as_str().map(str::to_owned))
            .collect();
        text.push_str(&format!("needs {}\n", needs.join(", ")));
    }
    text.push_str(&format!("prompt:\n{}\n", job.schedule.spec.prompt));
    if runs.is_empty() {
        text.push_str("no runs yet\n");
    }
    for run in runs {
        text.push_str(&format!(
            "{}  fired {}  {}",
            run.run_id,
            run.fired_at,
            state(run)
        ));
        if let Some(session) = &run.session_id {
            text.push_str(&format!("  session {session}"));
        }
        if let Some(message) = &run.message {
            text.push_str(&format!("  ({message})"));
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_shot_time_is_read_in_the_jobs_timezone_unless_it_names_its_offset() {
        let at = |text: &str, tz: &str| schedule_time(None, Some(text), tz).unwrap().unwrap();
        assert_eq!(
            at("2027-01-15 09:30", "Europe/Vilnius"),
            ScheduleTime::At("2027-01-15T07:30:00Z".parse().unwrap())
        );
        assert_eq!(
            at("2027-01-15T09:30:00Z", "Europe/Vilnius"),
            ScheduleTime::At("2027-01-15T09:30:00Z".parse().unwrap())
        );
        assert!(schedule_time(None, Some("tomorrow"), "UTC").is_err());
        assert_eq!(schedule_time(None, None, "UTC").unwrap(), None);
        assert_eq!(
            schedule_time(Some("0 3 * * *".into()), None, "UTC").unwrap(),
            Some(ScheduleTime::Cron("0 3 * * *".into()))
        );
    }

    #[test]
    fn options_replace_only_what_they_give() {
        let spec = ScheduleSpec {
            name: "Nightly".into(),
            prompt: "Fix things.".into(),
            when: ScheduleTime::Cron("0 3 * * *".into()),
            timezone: "UTC".into(),
            project_id: ProjectId::new("github.com/org/app"),
            provider: None,
            model: None,
            needs: Vec::new(),
            deadline_secs: DEFAULT_SCHEDULE_DEADLINE_SECS,
        };
        let none = Options {
            prompt: None,
            timezone: None,
            provider: None,
            model: None,
            needs: None,
            deadline: None,
        };
        assert_eq!(apply(spec.clone(), none).unwrap(), spec);
        let all = Options {
            prompt: Some("Fix the Mac app.".into()),
            timezone: Some("Europe/Vilnius".into()),
            provider: Some("claude".into()),
            model: Some("opus".into()),
            needs: Some(vec![NeedArg::Macos, NeedArg::Xcode]),
            deadline: Some("2h".into()),
        };
        let applied = apply(spec, all).unwrap();
        assert_eq!(applied.prompt, "Fix the Mac app.");
        assert_eq!(applied.timezone, "Europe/Vilnius");
        assert_eq!(applied.provider, Some(Provider::Claude));
        assert_eq!(applied.model.as_deref(), Some("opus"));
        assert_eq!(applied.needs, [Need::Macos, Need::Xcode]);
        assert_eq!(applied.deadline_secs, 7200);
    }

    #[test]
    fn a_job_is_named_by_its_id_or_its_own_name() {
        let job = |id: &str, name: &str| ScheduleSummary {
            schedule: herder_protocol::Schedule {
                schedule_id: ScheduleId::new(id),
                spec: ScheduleSpec {
                    name: name.into(),
                    prompt: "p".into(),
                    when: ScheduleTime::Cron("0 3 * * *".into()),
                    timezone: "UTC".into(),
                    project_id: ProjectId::new("x"),
                    provider: None,
                    model: None,
                    needs: Vec::new(),
                    deadline_secs: 1,
                },
                paused: false,
                created_by: herder_protocol::UserId::new("u"),
                created_at: Timestamp::UNIX_EPOCH,
            },
            next_fire: None,
            last_run: None,
        };
        let jobs = [
            job("01A", "Nightly"),
            job("01B", "Twice"),
            job("01C", "Twice"),
        ];
        assert_eq!(pick(&jobs, "Nightly").unwrap(), ScheduleId::new("01A"));
        assert_eq!(pick(&jobs, "01C").unwrap(), ScheduleId::new("01C"));
        assert!(pick(&jobs, "Twice").is_err());
        assert!(pick(&jobs, "Never").is_err());
    }
}
