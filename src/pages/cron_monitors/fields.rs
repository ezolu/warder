//! The fields for the settings of a Cron Monitor, in the form for a new one and in those on its page.

use jiff::tz;
use serde::Deserialize;

use crate::{
    cron_monitors::{
        CronMonitor, FAILURES_TO_OPEN, MAY_START_LATE, MAY_TAKE, MOST_MINUTES, MOST_RUNS,
        SUCCESSES_TO_RESOLVE, Schedule, Settings, TIME_ZONE, Unit, time_zone,
    },
    pages::{field::Field, number},
    people::{LONGEST_NAME, name_problem},
};

/// The two kinds of schedule, as the form names them.
pub const CRONTAB: &str = "crontab";
pub const INTERVAL: &str = "interval";

/// A field that people type into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Slug,
    Name,
    Crontab,
    Every,
    TimeZone,
    MayStartLate,
    MayTake,
    FailuresToOpen,
    SuccessesToResolve,
}

/// What a form sends. A setting that is not in it stays as it is.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Typed {
    slug: Option<String>,
    name: Option<String>,
    /// [`CRONTAB`] or [`INTERVAL`]. The fields of the other are not shown, and nothing in them counts.
    schedule: Option<String>,
    crontab: Option<String>,
    every: Option<String>,
    unit: Option<String>,
    time_zone: Option<String>,
    may_start_late: Option<String>,
    may_take: Option<String>,
    failures_to_open: Option<String>,
    successes_to_resolve: Option<String>,
}

/// What that means.
pub struct Wanted {
    pub slug: Option<String>,
    /// Empty to call it by its slug.
    pub name: Option<String>,
    pub settings: Settings,
}

/// What is wrong with what was typed there.
pub type Problem = (Input, String);

impl Typed {
    /// What the form for a new one starts with.
    pub fn defaults() -> Self {
        Self {
            slug: Some(String::new()),
            name: Some(String::new()),
            schedule: Some(CRONTAB.to_owned()),
            crontab: Some(String::new()),
            every: Some("15".to_owned()),
            unit: Some(Unit::Minute.name().to_owned()),
            time_zone: Some(TIME_ZONE.to_owned()),
            may_start_late: Some(MAY_START_LATE.to_string()),
            may_take: Some(MAY_TAKE.to_string()),
            failures_to_open: Some(FAILURES_TO_OPEN.to_string()),
            successes_to_resolve: Some(SUCCESSES_TO_RESOLVE.to_string()),
        }
    }

    /// The same with what `self` has instead.
    pub fn or(self, other: Self) -> Self {
        Self {
            slug: self.slug.or(other.slug),
            name: self.name.or(other.name),
            schedule: self.schedule.or(other.schedule),
            crontab: self.crontab.or(other.crontab),
            every: self.every.or(other.every),
            unit: self.unit.or(other.unit),
            time_zone: self.time_zone.or(other.time_zone),
            may_start_late: self.may_start_late.or(other.may_start_late),
            may_take: self.may_take.or(other.may_take),
            failures_to_open: self.failures_to_open.or(other.failures_to_open),
            successes_to_resolve: self.successes_to_resolve.or(other.successes_to_resolve),
        }
    }

    fn is_interval(&self) -> bool {
        self.schedule.as_deref() == Some(INTERVAL)
    }

    /// Reads all of it, or says everything that is wrong, in the order of the fields.
    pub fn read(&self) -> Result<Wanted, Vec<Problem>> {
        let mut reader = Reader::default();
        let slug = reader.read(Input::Slug, &self.slug, |slug| match name_problem(slug) {
            _ if slug.is_empty() => Err("Enter a slug.".to_owned()),
            Some(problem) => Err(problem.to_owned()),
            None => Ok(slug.to_owned()),
        });
        let name = reader.read(Input::Name, &self.name, |name| {
            let problem = name_problem(name).filter(|_| !name.is_empty());
            problem.map_or(Ok(name.to_owned()), |it| Err(it.to_owned()))
        });
        let schedule = match self.schedule {
            None => None,
            Some(_) if self.is_interval() => {
                let unit = self.unit.as_deref().and_then(Unit::named);
                reader.read(Input::Every, &self.every, |every| interval(every, unit))
            }
            Some(_) => reader.read(Input::Crontab, &self.crontab, |crontab| {
                let problem = "Enter five fields, such as 0 2 * * *, or a name such as @daily. They must \
                    have a time that comes, and at most one each minute.";
                Schedule::crontab(crontab).ok_or_else(|| problem.to_owned())
            }),
        };
        let time_zone = match self.is_interval() {
            true => None,
            false => reader.read(Input::TimeZone, &self.time_zone, |name| match name {
                "" => Ok(TIME_ZONE.to_owned()),
                name => time_zone(name).ok_or_else(|| {
                    "There is no such time zone. Enter a name such as Europe/London.".to_owned()
                }),
            }),
        };
        let mut count = |input, typed, most| reader.read(input, typed, |it| whole(it, most));
        let settings = Settings {
            schedule,
            time_zone,
            may_start_late: count(Input::MayStartLate, &self.may_start_late, MOST_MINUTES),
            may_take: count(Input::MayTake, &self.may_take, MOST_MINUTES),
            failures_to_open: count(Input::FailuresToOpen, &self.failures_to_open, MOST_RUNS),
            successes_to_resolve: count(
                Input::SuccessesToResolve,
                &self.successes_to_resolve,
                MOST_RUNS,
            ),
        };
        match reader.problems.is_empty() {
            true => Ok(Wanted {
                slug,
                name,
                settings,
            }),
            false => Err(reader.problems),
        }
    }
}

impl From<&CronMonitor> for Typed {
    fn from(monitor: &CronMonitor) -> Self {
        let defaults = Self::defaults();
        let (kind, crontab, every, unit) = match &monitor.schedule {
            Schedule::Crontab(crontab) => {
                let crontab = Some(crontab.clone());
                (CRONTAB, crontab, defaults.every, defaults.unit)
            }
            Schedule::Interval { every, unit } => {
                let (every, unit) = (every.to_string(), unit.name().to_owned());
                (INTERVAL, defaults.crontab, Some(every), Some(unit))
            }
        };
        Self {
            slug: None,
            name: Some(monitor.name.clone()),
            schedule: Some(kind.to_owned()),
            crontab,
            every,
            unit,
            time_zone: Some(monitor.time_zone.clone()),
            may_start_late: Some(monitor.may_start_late.to_string()),
            may_take: Some(monitor.may_take.to_string()),
            failures_to_open: Some(monitor.failures_to_open.to_string()),
            successes_to_resolve: Some(monitor.successes_to_resolve.to_string()),
        }
    }
}

/// Collects what is wrong.
#[derive(Default)]
struct Reader {
    problems: Vec<Problem>,
}

impl Reader {
    /// Reads what was `typed` into `input` with `read`, without spaces around it, if the form has that.
    fn read<T>(
        &mut self,
        input: Input,
        typed: &Option<String>,
        read: impl FnOnce(&str) -> Result<T, String>,
    ) -> Option<T> {
        match read(typed.as_ref()?.trim()) {
            Ok(value) => Some(value),
            Err(problem) => {
                self.problems.push((input, problem));
                None
            }
        }
    }
}

fn interval(every: &str, unit: Option<Unit>) -> Result<Schedule, String> {
    let unit = unit.ok_or("A job can run at most once a minute.")?;
    let schedule = every.parse().ok();
    let schedule = schedule.and_then(|every| Schedule::interval(every, unit));
    schedule.ok_or_else(|| up_to(Schedule::longest_interval(unit)))
}

/// A number from 1 to `most`.
fn whole(typed: &str, most: u32) -> Result<u32, String> {
    let count = typed.parse().ok();
    let count = count.filter(|count| (1..=most).contains(count));
    count.ok_or_else(|| up_to(most))
}

fn up_to(most: impl Into<i64>) -> String {
    format!("Enter a whole number from 1 to {}.", number(most))
}

/// Those fields as they are drawn, with what was typed and what is wrong with it.
pub struct Fields {
    typed: Typed,
    problems: Vec<Problem>,
    /// The names that the field for the time zone offers.
    zones: Vec<String>,
}

impl Fields {
    pub fn new(typed: Typed, problems: Vec<Problem>) -> Self {
        let zones = tz::db().available();
        let zones = zones.map(|name| name.as_str().to_owned());
        // The others are older names for the same, or for a fixed distance from UTC.
        let zones = zones
            .filter(|name| name == TIME_ZONE || name.contains('/') && !name.starts_with("Etc/"));
        Self {
            typed,
            problems,
            zones: zones.collect(),
        }
    }

    /// Whether something is wrong in one of `inputs`.
    pub fn is_wrong(&self, inputs: &[Input]) -> bool {
        self.problems.iter().any(|(it, _)| inputs.contains(it))
    }

    pub fn is_interval(&self) -> bool {
        self.typed.is_interval()
    }

    /// The time zone, unless the field for it belongs to the schedule, as it does in the form for a new one.
    pub fn zone_elsewhere(&self) -> Option<&str> {
        let is_new = self.typed.slug.is_some();
        self.typed.time_zone.as_deref().filter(|_| !is_new)
    }

    /// The units of an interval, and whether each is chosen.
    pub fn units(&self) -> impl Iterator<Item = (&'static str, bool)> {
        let chosen = self.typed.unit.as_deref();
        let units = Unit::ALL.into_iter().map(Unit::name);
        units.map(move |name| (name, Some(name) == chosen))
    }

    pub fn draw(&self, input: Input) -> Field<'_> {
        let typed = &self.typed;
        let (name, label, typed, help) = match input {
            Input::Slug => {
                let help = "The job sends it with its Check-ins. It cannot be changed later.";
                ("slug", "Slug", &typed.slug, help)
            }
            Input::Name => ("name", "Name", &typed.name, ""),
            Input::Crontab => {
                let help = "Five fields, or a name such as @daily.";
                ("crontab", "Crontab", &typed.crontab, help)
            }
            Input::Every => ("every", "Every", &typed.every, ""),
            Input::TimeZone => {
                let help = "The one that the crontab goes by.";
                ("time_zone", "Time zone", &typed.time_zone, help)
            }
            Input::MayStartLate => {
                let (label, help) = (
                    "Minutes it may start late",
                    "After that, the run is missed.",
                );
                ("may_start_late", label, &typed.may_start_late, help)
            }
            Input::MayTake => {
                let (label, help) = ("Minutes it may take", "After that, it took too long.");
                ("may_take", label, &typed.may_take, help)
            }
            Input::FailuresToOpen => {
                let label = "Failures in a row that open an Issue";
                let help = "Runs that are missed or take too long count, too.";
                ("failures_to_open", label, &typed.failures_to_open, help)
            }
            Input::SuccessesToResolve => {
                let label = "Successes in a row that resolve it";
                let typed = &typed.successes_to_resolve;
                ("successes_to_resolve", label, typed, "")
            }
        };
        let field = Field::new(label, name, "text", "off")
            .value(typed.as_deref().unwrap_or_default())
            .help(help);
        // Only one kind of schedule is shown. If the fields of the other were required, the browser would not send the
        // form, and could not say why.
        let field = match input {
            Input::Slug => field.longest(LONGEST_NAME),
            Input::Name => field.longest(LONGEST_NAME).optional("The same as the slug"),
            Input::Crontab => field.optional("0 2 * * *"),
            Input::TimeZone => field.optional(TIME_ZONE).offers(&self.zones),
            Input::Every => field.number().optional("15"),
            _ => field.number(),
        };
        let problem = self.problems.iter().find(|(it, _)| *it == input);
        let field = field.problem(problem.map(|(_, problem)| problem.as_str()));
        match self.problems.first() {
            Some((first, _)) if *first == input => field.focused(),
            _ => field,
        }
    }
}
