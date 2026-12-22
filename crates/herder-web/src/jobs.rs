//! A hub's Scheduled jobs as the web app words them (`docs/specs/scheduled-jobs.md`): each
//! job's schedule in words, its next run, how a run went, and the form that creates or edits
//! one. Unit tests cover the words; the pages are `jobs_view`.

use herder_protocol::{
    DEFAULT_SCHEDULE_DEADLINE_SECS, Need, ProjectId, Provider, RunState, ScheduleSpec,
    ScheduleSummary, ScheduleTime, Timestamp,
};

use crate::hub::list;

const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// The providers a job may pick, in the order the editor lists them.
pub const PROVIDERS: [Provider; 6] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Cursor,
    Provider::Gemini,
    Provider::Grok,
    Provider::Opencode,
];

/// What a machine needs, in the editor's order, with its name.
pub const NEEDS: [(Need, &str); 3] = [
    (Need::Macos, "macOS"),
    (Need::Linux, "Linux"),
    (Need::Xcode, "Xcode"),
];

/// A cron expression in words, read in the job's timezone: "Every day at 03:00",
/// "Weekdays at 09:30", "Every 15 minutes". One it cannot say plainly is shown as it is.
pub fn cron_words(expr: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    let plain = || format!("Cron {}", fields.join(" "));
    let [minute, hour, dom, month, dow] = fields[..] else {
        return plain();
    };
    let number = |field: &str, max: u32| field.parse::<u32>().ok().filter(|n| *n <= max);
    if month != "*" {
        return plain();
    }
    if hour == "*" && dom == "*" && dow == "*" {
        if minute == "*" {
            return "Every minute".to_owned();
        }
        if let Some(step) = minute.strip_prefix("*/").and_then(|s| number(s, 59)) {
            return match step {
                1 => "Every minute".to_owned(),
                n => format!("Every {n} minutes"),
            };
        }
        if let Some(m) = number(minute, 59) {
            return format!("Every hour at :{m:02}");
        }
        return plain();
    }
    let (Some(m), Some(h)) = (number(minute, 59), number(hour, 23)) else {
        return plain();
    };
    let at = format!("{h:02}:{m:02}");
    match (dom, dow) {
        ("*", "*") => format!("Every day at {at}"),
        ("*", "1-5") => format!("Weekdays at {at}"),
        ("*", "0,6" | "6,0" | "6-7" | "6,7") => format!("Weekends at {at}"),
        ("*", days) => {
            let names: Option<Vec<&str>> = days
                .split(',')
                .map(|d| number(d, 7).map(|d| DAYS[d as usize % 7]))
                .collect();
            match names {
                Some(names) if names.len() == 1 => format!("Every {} at {at}", names[0]),
                Some(names) => {
                    let plural: Vec<String> = names.iter().map(|n| format!("{n}s")).collect();
                    format!("{} at {at}", list(&plural))
                }
                None => plain(),
            }
        }
        (day, "*") => match number(day, 31).filter(|d| *d > 0) {
            Some(day) => format!("Monthly on day {day} at {at}"),
            None => plain(),
        },
        _ => plain(),
    }
}

/// `at` in `timezone`, as a job's times are said: "17 Dec 2026, 03:00". In UTC when the
/// timezone is unknown.
pub fn local(at: Timestamp, timezone: &str) -> String {
    let zoned = at
        .in_tz(timezone)
        .unwrap_or_else(|_| at.to_zoned_datetime(jiff::tz::TimeZone::UTC));
    zoned.strftime("%-d %b %Y, %H:%M").to_string()
}

/// When a job fires, in words, with its timezone: "Every day at 03:00 · Europe/Vilnius".
pub fn when_words(when: &ScheduleTime, timezone: &str) -> String {
    match when {
        ScheduleTime::Cron(expr) => format!("{} · {timezone}", cron_words(expr)),
        ScheduleTime::At(at) => format!("Once, {} · {timezone}", local(*at, timezone)),
    }
}

/// "in 5 h", as the Jobs list says a next run.
pub fn until(at: Timestamp, now: Timestamp) -> String {
    let seconds = (at.as_second() - now.as_second()).max(0);
    match seconds {
        ..60 => "in under a minute".to_owned(),
        60..3600 => format!("in {} min", seconds / 60),
        3600..86_400 => format!("in {} h", seconds / 3600),
        _ => format!("in {} d", seconds / 86_400),
    }
}

/// What the list and page say of a job's next run.
pub fn next_words(job: &ScheduleSummary, now: Timestamp) -> String {
    if job.schedule.paused {
        return "Paused".to_owned();
    }
    match job.next_fire {
        Some(next) => format!(
            "Next {} ({})",
            until(next, now),
            local(next, &job.schedule.spec.timezone)
        ),
        None => "No run ahead".to_owned(),
    }
}

/// How a run went, as its row says it, and the class of its glyph.
pub fn outcome(state: RunState) -> (&'static str, &'static str) {
    match state {
        RunState::Pending => ("Waiting for a machine", "idle"),
        RunState::Running => ("Running", "running"),
        RunState::Done => ("Done", "done"),
        RunState::Failed => ("Failed", "failed"),
        RunState::Skipped => ("Skipped: the previous run was still going", "needs-you"),
        RunState::Missed => ("Missed: no machine took it in time", "needs-you"),
    }
}

/// How long a run waits for a machine, in words: "12 h", "30 min".
pub fn deadline_words(seconds: u64) -> String {
    match seconds {
        s if s >= 3600 && s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} min", s.div_ceil(60)),
    }
}

/// The browser's timezone, by its IANA name, or UTC.
pub fn own_timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .unwrap_or("UTC")
        .to_owned()
}

/// What the create and edit form holds, as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub name: String,
    pub prompt: String,
    /// The project's id, as picked or typed.
    pub project: String,
    /// Whether it repeats on `cron`, else fires once at `at`.
    pub repeats: bool,
    pub cron: String,
    /// "2026-12-24T09:00", as a `datetime-local` field gives it, in `timezone`.
    pub at: String,
    pub timezone: String,
    pub provider: Option<Provider>,
    pub model: String,
    pub needs: Vec<Need>,
    pub deadline_secs: u64,
}

impl Form {
    /// A new job on `project`: every day at 03:00 in `timezone`.
    pub fn new(project: Option<&ProjectId>, timezone: String) -> Self {
        Self {
            project: project.map(ToString::to_string).unwrap_or_default(),
            repeats: true,
            cron: "0 3 * * *".to_owned(),
            timezone,
            deadline_secs: DEFAULT_SCHEDULE_DEADLINE_SECS,
            ..Self::default()
        }
    }

    /// The job as it is, to edit.
    pub fn of(spec: &ScheduleSpec) -> Self {
        let (repeats, cron, at) = match &spec.when {
            ScheduleTime::Cron(expr) => (true, expr.clone(), String::new()),
            ScheduleTime::At(at) => (
                false,
                String::new(),
                at.in_tz(&spec.timezone)
                    .map(|z| z.strftime("%Y-%m-%dT%H:%M").to_string())
                    .unwrap_or_default(),
            ),
        };
        Self {
            name: spec.name.clone(),
            prompt: spec.prompt.clone(),
            project: spec.project_id.to_string(),
            repeats,
            cron,
            at,
            timezone: spec.timezone.clone(),
            provider: spec.provider.clone(),
            model: spec.model.clone().unwrap_or_default(),
            needs: spec.needs.clone(),
            deadline_secs: spec.deadline_secs,
        }
    }

    /// The job's spec, or what to fix first.
    pub fn spec(&self) -> Result<ScheduleSpec, String> {
        let name = self.name.trim();
        if name.is_empty() || name.contains('\n') {
            return Err("Give the job a name, on one line.".to_owned());
        }
        let prompt = self.prompt.trim();
        if prompt.is_empty() {
            return Err("Write the prompt each run starts with.".to_owned());
        }
        let project = self.project.trim();
        if project.is_empty() {
            return Err("Pick the project each run works on.".to_owned());
        }
        let timezone = self.timezone.trim();
        if jiff::tz::TimeZone::get(timezone).is_err() {
            return Err(format!(
                "{timezone:?} is not a timezone herder knows. Use an IANA name, such as \
                 Europe/Vilnius."
            ));
        }
        let when = if self.repeats {
            let fields: Vec<&str> = self.cron.split_whitespace().collect();
            if fields.len() != 5 {
                return Err(
                    "A schedule is 5 fields: minute, hour, day of month, month, day of week, \
                     such as 0 3 * * * for every day at 03:00."
                        .to_owned(),
                );
            }
            ScheduleTime::Cron(fields.join(" "))
        } else {
            let typed = self.at.trim().replace(' ', "T");
            let at = jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M", &typed)
                .ok()
                .and_then(|civil| civil.in_tz(timezone).ok())
                .map(|zoned| zoned.timestamp())
                .ok_or("Pick the day and time it runs.")?;
            ScheduleTime::At(at)
        };
        let model = self.model.trim();
        Ok(ScheduleSpec {
            name: name.to_owned(),
            prompt: prompt.to_owned(),
            when,
            timezone: timezone.to_owned(),
            project_id: ProjectId::new(project),
            provider: self.provider.clone(),
            model: (!model.is_empty()).then(|| model.to_owned()),
            needs: self.needs.clone(),
            deadline_secs: self.deadline_secs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cron_expression_reads_in_words() {
        assert_eq!(cron_words("0 3 * * *"), "Every day at 03:00");
        assert_eq!(cron_words("30 9 * * 1-5"), "Weekdays at 09:30");
        assert_eq!(cron_words("*/15 * * * *"), "Every 15 minutes");
        assert_eq!(cron_words("5 * * * *"), "Every hour at :05");
        assert_eq!(cron_words("0 8 * * 1,3"), "Mondays and Wednesdays at 08:00");
        assert_eq!(cron_words("0 8 1 * *"), "Monthly on day 1 at 08:00");
        assert_eq!(cron_words("0 8 * 1 *"), "Cron 0 8 * 1 *");
    }

    #[test]
    fn a_next_run_says_how_soon_and_when() {
        let now: Timestamp = "2026-12-22T10:00:00Z".parse().unwrap_or_else(|_| panic!());
        let next: Timestamp = "2026-12-22T15:00:00Z".parse().unwrap_or_else(|_| panic!());
        assert_eq!(until(next, now), "in 5 h");
        assert_eq!(local(next, "Europe/Vilnius"), "22 Dec 2026, 17:00");
        assert_eq!(deadline_words(12 * 3600), "12 h");
        assert_eq!(deadline_words(1800), "30 min");
    }

    #[test]
    fn the_form_makes_a_spec_or_says_what_to_fix() {
        let mut form = Form::new(None, "Europe/Vilnius".to_owned());
        form.name = "Nightly".to_owned();
        form.prompt = "Run the nightly job.".to_owned();
        assert_eq!(
            form.spec().err().as_deref(),
            Some("Pick the project each run works on.")
        );
        form.project = "github.com/x/trip".to_owned();
        let spec = form.spec().unwrap_or_else(|why| panic!("{why}"));
        assert_eq!(spec.when, ScheduleTime::Cron("0 3 * * *".to_owned()));
        assert_eq!(spec.deadline_secs, DEFAULT_SCHEDULE_DEADLINE_SECS);
        form.repeats = false;
        form.at = "2026-12-24T09:00".to_owned();
        let once = form.spec().unwrap_or_else(|why| panic!("{why}"));
        assert_eq!(
            once.when,
            ScheduleTime::At("2026-12-24T07:00:00Z".parse().unwrap_or_else(|_| panic!()))
        );
        assert_eq!(Form::of(&once).at, "2026-12-24T09:00");
        form.timezone = "Mars/Base".to_owned();
        assert!(form.spec().is_err());
    }
}
