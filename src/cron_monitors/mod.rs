//! Cron Monitors: the scheduled jobs that Warder expects to hear from, and the runs that their Check-ins report (ADRs
//! 0001 and 0022).

mod check_in;
mod schedule;
mod storing;

use std::{fmt, str::FromStr};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};

pub use self::{
    check_in::{CheckIn, Outcome, Settings},
    schedule::Schedule,
    storing::{NewCheckIn, store},
};
use crate::{
    projects::Project,
    storage::{self, Storage, timestamp},
};

/// How many Cron Monitors and how many runs a page has.
const LISTED: usize = 50;

/// How many Environments are read of a Cron Monitor, for its page and for the list. Few have more than three.
const MOST_ENVIRONMENTS: i64 = 100;
const ENVIRONMENTS_IN_LIST: i64 = 6;

/// With its settings.
#[derive(Clone, Debug, PartialEq)]
pub struct CronMonitor {
    pub id: i64,
    pub slug: String,
    /// The slug, unless someone gave it another.
    pub name: String,
    pub schedule: Schedule,
    /// Its name in the IANA's database. Only a crontab needs it.
    pub time_zone: String,
    /// In minutes, as is the next.
    pub may_start_late: u32,
    pub may_take: u32,
    pub failures_to_open: u32,
    pub successes_to_resolve: u32,
    pub set_by_code: SetByCode,
}

/// The settings that the last run sent. They are stored as the sum of these numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SetByCode(u8);

impl SetByCode {
    pub const SCHEDULE: Self = Self(1);
    pub const TIME_ZONE: Self = Self(2);
    pub const MAY_START_LATE: Self = Self(4);
    pub const MAY_TAKE: Self = Self(8);
    pub const FAILURES_TO_OPEN: Self = Self(16);
    pub const SUCCESSES_TO_RESOLVE: Self = Self(32);

    fn of(sent: &Settings) -> Self {
        let sent = [
            (sent.schedule.is_some(), Self::SCHEDULE),
            (sent.time_zone.is_some(), Self::TIME_ZONE),
            (sent.may_start_late.is_some(), Self::MAY_START_LATE),
            (sent.may_take.is_some(), Self::MAY_TAKE),
            (sent.failures_to_open.is_some(), Self::FAILURES_TO_OPEN),
            (
                sent.successes_to_resolve.is_some(),
                Self::SUCCESSES_TO_RESOLVE,
            ),
        ];
        let sent = sent.into_iter().filter(|(is_sent, _)| *is_sent);
        sent.fold(Self::default(), |all, (_, one)| all.and(one))
    }

    fn and(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn has(self, setting: Self) -> bool {
        self.0 & setting.0 != 0
    }
}

/// An Environment of a Cron Monitor, with its last run.
#[derive(Clone, Debug)]
pub struct Environment {
    id: i64,
    pub name: String,
    /// `None` once all its runs have expired.
    pub last_run: Option<Run>,
}

#[derive(Clone, Debug)]
pub struct Run {
    id: i64,
    pub started_at: Timestamp,
    /// `None` while it is in progress.
    pub outcome: Option<Outcome>,
    /// In milliseconds. `None` while it is in progress, or if the job never said when it started.
    pub took: Option<i64>,
}

/// Some Cron Monitors of a Project, by slug, each with the first of its Environments by name.
#[derive(Debug)]
pub struct Listed {
    pub monitors: Vec<(CronMonitor, Vec<Environment>)>,
    /// The slug after which the next page goes on, if there is one.
    pub next: Option<String>,
}

/// Some runs in an Environment, the last first.
#[derive(Debug)]
pub struct Runs {
    pub runs: Vec<Run>,
    /// Where the next page goes on, if there is one.
    pub next: Option<Position>,
}

/// A place in the list of runs: after the one that started then and has this id.
#[derive(Clone, Copy, Debug)]
pub struct Position {
    started_at: i64,
    id: i64,
}

impl fmt::Display for Position {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}_{}", self.started_at, self.id)
    }
}

impl FromStr for Position {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let (started_at, id) = text.split_once('_').ok_or(())?;
        Ok(Self {
            started_at: started_at.parse().map_err(|_| ())?,
            id: id.parse().map_err(|_| ())?,
        })
    }
}

/// Reads them for the pages. Cloning it is cheap.
#[derive(Clone)]
pub struct CronMonitors {
    storage: Storage,
}

impl CronMonitors {
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// Those of `project` with a slug after `after`.
    pub async fn list(&self, project: &Project, after: String) -> Result<Listed, storage::Error> {
        let project = project.id;
        let find = move |main: &Transaction<'_>| {
            let mut query = main.prepare_cached(
                "SELECT * FROM cron_monitors WHERE project_id = ?1 AND slug > ?2 ORDER BY slug LIMIT ?3",
            )?;
            let found = query.query_map((project, after, LISTED as i64 + 1), read_monitor)?;
            let mut found: Vec<CronMonitor> = found.collect::<Result<_, _>>()?;
            let has_more = found.len() > LISTED;
            found.truncate(LISTED);
            let next = found.last().filter(|_| has_more);
            let next = next.map(|last| last.slug.clone());
            let monitors = found.into_iter().map(|monitor| {
                let environments = environments(main, monitor.id, ENVIRONMENTS_IN_LIST)?;
                Ok((monitor, environments))
            });
            Ok(Listed {
                monitors: monitors.collect::<Result<_, storage::Error>>()?,
                next,
            })
        };
        self.storage.read(find).await
    }

    /// The one of `project` with the id `id`, if there is one, and its Environments by name.
    pub async fn open(
        &self,
        project: &Project,
        id: i64,
    ) -> Result<Option<(CronMonitor, Vec<Environment>)>, storage::Error> {
        let project = project.id;
        let find = move |main: &Transaction<'_>| {
            let sql = "SELECT * FROM cron_monitors WHERE id = ?1 AND project_id = ?2";
            let mut query = main.prepare_cached(sql)?;
            let found = query.query_row([id, project], read_monitor).optional()?;
            let Some(monitor) = found else {
                return Ok(None);
            };
            let environments = environments(main, monitor.id, MOST_ENVIRONMENTS)?;
            Ok(Some((monitor, environments)))
        };
        self.storage.read(find).await
    }

    /// The runs in `environment` after `after`, or the last ones.
    pub async fn runs(
        &self,
        environment: &Environment,
        after: Option<Position>,
    ) -> Result<Runs, storage::Error> {
        let environment = environment.id;
        let after = after.unwrap_or(Position {
            started_at: i64::MAX,
            id: i64::MAX,
        });
        let find = move |main: &Transaction<'_>| {
            let mut runs = runs_after(main, environment, after, LISTED + 1)?;
            let has_more = runs.len() > LISTED;
            runs.truncate(LISTED);
            let next = runs.last().filter(|_| has_more).map(|last| Position {
                started_at: last.started_at.as_millisecond(),
                id: last.id,
            });
            Ok(Runs { runs, next })
        };
        self.storage.read(find).await
    }
}

fn environments(
    main: &Transaction<'_>,
    monitor: i64,
    most: i64,
) -> Result<Vec<Environment>, storage::Error> {
    let sql =
        "SELECT id, name FROM cron_environments WHERE cron_monitor_id = ?1 ORDER BY name LIMIT ?2";
    let mut query = main.prepare_cached(sql)?;
    let found = query.query_map([monitor, most], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let last = Position {
        started_at: i64::MAX,
        id: i64::MAX,
    };
    let environments = found.map(|found| {
        let (id, name) = found?;
        Ok(Environment {
            id,
            name,
            last_run: runs_after(main, id, last, 1)?.pop(),
        })
    });
    environments.collect()
}

fn runs_after(
    main: &Transaction<'_>,
    environment: i64,
    after: Position,
    most: usize,
) -> Result<Vec<Run>, storage::Error> {
    let mut query = main.prepare_cached(
        "SELECT id, started_at, result, took FROM runs
        WHERE cron_environment_id = ?1 AND (started_at, id) < (?2, ?3)
        ORDER BY started_at DESC, id DESC LIMIT ?4",
    )?;
    let values = [environment, after.started_at, after.id, most as i64];
    let runs = query.query_map(values, |row| {
        let result: Option<String> = row.get(2)?;
        Ok(Run {
            id: row.get(0)?,
            started_at: timestamp(1, row.get(1)?)?,
            outcome: result.and_then(|result| Outcome::named(&result)),
            took: row.get(3)?,
        })
    })?;
    Ok(runs.collect::<Result<_, _>>()?)
}

/// Reads a row with all columns of `cron_monitors`.
fn read_monitor(row: &Row<'_>) -> rusqlite::Result<CronMonitor> {
    let slug: String = row.get("slug")?;
    let name: Option<String> = row.get("name")?;
    let crontab: Option<String> = row.get("crontab")?;
    Ok(CronMonitor {
        id: row.get("id")?,
        name: name.unwrap_or_else(|| slug.clone()),
        slug,
        schedule: match crontab {
            Some(crontab) => Schedule::Crontab(crontab),
            None => Schedule::Interval {
                every: row.get("interval")?,
                unit: row.get("interval_unit")?,
            },
        },
        time_zone: row.get("time_zone")?,
        may_start_late: row.get("may_start_late")?,
        may_take: row.get("may_take")?,
        failures_to_open: row.get("failures_to_open")?,
        successes_to_resolve: row.get("successes_to_resolve")?,
        set_by_code: SetByCode(row.get("set_by_code")?),
    })
}
