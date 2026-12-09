//! Cron Monitors: the scheduled jobs that Warder expects to hear from, and the runs that their Check-ins report (ADRs
//! 0001 and 0022).

mod check_in;
mod crontab;
pub mod expiry;
mod in_a_row;
mod judging;
mod managing;
mod periods;
mod schedule;
mod storing;
mod timeline;

use std::{fmt, str::FromStr};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};
use tokio::sync::watch;

use self::timeline::{ENVIRONMENTS, MONITOR_HAS_FAILURES};
pub use self::{
    check_in::{
        CheckIn, ENVIRONMENT, MOST_MINUTES, MOST_RUNS, Mistake, Outcome, Settings, time_zone,
    },
    judging::{Judgement, Judging},
    managing::Edited,
    schedule::{Schedule, Unit},
    storing::NewCheckIn,
    timeline::{Counts, SLOT, SLOTS, Timeline},
};
use crate::{
    Clock,
    events::{self, Actor, State as IssueState},
    listening::Period,
    projects::Project,
    storage::{self, Storage, timestamp},
};

/// What the settings are unless someone or the job says otherwise (ADR 0022). The schedule has no default.
pub const TIME_ZONE: &str = "UTC";
pub const MAY_START_LATE: u32 = 1;
pub const MAY_TAKE: u32 = 30;
pub const FAILURES_TO_OPEN: u32 = 1;
pub const SUCCESSES_TO_RESOLVE: u32 = 1;

/// How many Cron Monitors and how many runs a page has.
const LISTED: usize = 50;

/// How many Environments are read of a Cron Monitor, for its page and for the list. Few have more than three. Those with
/// failures in the last 24 hours go first.
const MOST_ENVIRONMENTS: usize = 100;
const ENVIRONMENTS_IN_LIST: usize = 5;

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

    /// Whether any of `settings` is among them.
    pub fn has(self, settings: Self) -> bool {
        self.0 & settings.0 != 0
    }
}

/// An Environment of a Cron Monitor, with its last run.
#[derive(Clone, Debug)]
pub struct Environment {
    id: i64,
    pub name: String,
    /// `None` once all its runs have expired.
    pub last_run: Option<Run>,
    /// When the next one is expected, if any is. It can be late already, as long as it is not missed.
    pub next_at: Option<Timestamp>,
    /// When someone stopped expecting runs, and who, until the next Check-in.
    pub stopped: Option<(Timestamp, Actor)>,
    /// The id of its Issue and what has become of that, if it ever had one.
    pub issue: Option<(i64, IssueState)>,
    /// Whether any run has failed in the last 24 hours.
    pub has_failures: bool,
}

#[derive(Clone, Debug)]
pub struct Run {
    id: i64,
    /// When it was expected. `None` for an extra run.
    pub due_at: Option<Timestamp>,
    /// When it was expected, if it did not start.
    pub started_at: Timestamp,
    pub state: State,
    /// Whether it was missed before it started.
    pub is_late: bool,
    /// Whether it has ended, as far as Warder knows.
    pub has_ended: bool,
    /// In milliseconds. `None` if it has not ended, or if the job never said when it started.
    pub took: Option<i64>,
}

/// What has become of a run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    InProgress,
    /// It passed its limit while Warder may not have heard its end, so nobody can tell.
    NoResult,
    Missed,
    /// It may still be in progress.
    TooLong,
    Ended(Outcome),
}

impl State {
    pub fn is_failure(self) -> bool {
        match self {
            Self::Missed | Self::TooLong | Self::Ended(Outcome::Failed) => true,
            Self::InProgress | Self::NoResult | Self::Ended(Outcome::Succeeded) => false,
        }
    }
}

/// Some Cron Monitors of a Project, by slug.
#[derive(Debug)]
pub struct Listed {
    pub monitors: Vec<ListedMonitor>,
    /// The slug after which the next page goes on, if there is one.
    pub next: Option<String>,
    /// How many the Project has on all pages, and how many of them had failures in the last 24 hours.
    pub all: i64,
    pub with_failures: i64,
}

#[derive(Debug)]
pub struct ListedMonitor {
    pub monitor: CronMonitor,
    /// By name. If there are too many, those with failures are among them first.
    pub environments: Vec<(Environment, Timeline)>,
    /// How many more there are, and how many of those had failures in the last 24 hours.
    pub more: usize,
    pub more_with_failures: usize,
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

/// Records and judges the runs, and reads them for the pages. Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct CronMonitors {
    storage: Storage,
    clock: Clock,
    /// When something can be judged next, as [`judging::next_due`] says. It follows each commit.
    next_due: watch::Sender<Option<Timestamp>>,
}

/// What is to be done once something was judged or recorded.
pub struct Changed {
    stored: Vec<(i64, Period)>,
    next_due: Option<Timestamp>,
}

impl CronMonitors {
    pub fn new(storage: Storage, clock: Clock) -> Self {
        Self {
            storage,
            clock,
            next_due: watch::Sender::default(),
        }
    }

    /// Notes for how long Warder did not run. This comes before the first request is taken, and before anything is
    /// recorded or judged.
    pub async fn start_listening(&self) -> Result<(), storage::Error> {
        let now = self.clock.now();
        let start = move |main: &Transaction<'_>| periods::start(main, now);
        self.storage.write(start).await
    }

    /// Records `check_ins`, which come in the order of the Backlog, and takes the envelopes with the ids `envelopes` out
    /// of it. Whatever became due before they arrived is judged first.
    pub async fn record(
        &self,
        envelopes: Vec<i64>,
        check_ins: Vec<NewCheckIn>,
    ) -> Result<(), storage::Error> {
        let this = self.clone();
        let record = move |main: &Transaction<'_>| {
            let store =
                |main: &Transaction<'_>| storing::store(main, &check_ins, this.storage.listening());
            let ((), changed) = this.change(main, store)?;
            Ok(changed)
        };
        let this = self.clone();
        let then = move |changed: &Changed| this.changed(changed);
        self.storage.write_processed(envelopes, record, then).await
    }

    /// Judges the first of what is due now.
    async fn judge_due(&self) -> Result<(), storage::Error> {
        let this = self.clone();
        let judge = move |main: &Transaction<'_>| {
            let (listening, now) = (this.storage.listening(), this.clock.now());
            // Otherwise nothing has to be written.
            if judging::has_due(main, listening, now)? {
                let judge = |main: &Transaction<'_>| judging::judge_due(main, listening, now);
                let ((), changed) = this.change(main, judge)?;
                return Ok(changed);
            }
            Ok(Changed {
                stored: Vec::new(),
                next_due: judging::next_due(main, listening, now)?,
            })
        };
        let this = self.clone();
        let then = move |changed: &Changed| this.changed(changed);
        self.storage.write_then(judge, then).await.map(drop)
    }

    /// Does `work`, after what Warder could not hear is stored, as that decides what can be judged.
    fn change<T>(
        &self,
        main: &Transaction<'_>,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, storage::Error>,
    ) -> Result<(T, Changed), storage::Error> {
        let listening = self.storage.listening();
        let stored = periods::store(main, listening)?;
        let done = work(main)?;
        let changed = Changed {
            stored,
            next_due: judging::next_due(main, listening, self.clock.now())?,
        };
        Ok((done, changed))
    }

    /// This runs after the commit.
    pub fn changed(&self, changed: &Changed) {
        self.storage.listening().forget_refused(&changed.stored);
        let next = changed.next_due;
        self.next_due
            .send_if_modified(|due| std::mem::replace(due, next) != next);
    }

    /// Those of `project` with a slug after `after`: all, or only those with failures in the last 24 hours.
    pub async fn list(
        &self,
        project: &Project,
        after: String,
        only_with_failures: bool,
    ) -> Result<Listed, storage::Error> {
        let project = project.id;
        let start = Timeline::start(self.clock.now());
        let find = move |main: &Transaction<'_>| {
            let from = start.as_millisecond();
            let count = main
                .prepare_cached(&format!(
                    "SELECT count(*), count(*) FILTER (WHERE {MONITOR_HAS_FAILURES}) FROM cron_monitors WHERE project_id = ?1"
                ))?
                .query_row([project, from], |row| Ok((row.get(0)?, row.get(1)?)));
            let (all, with_failures) = count?;
            let only = if only_with_failures {
                MONITOR_HAS_FAILURES
            } else {
                "TRUE"
            };
            let mut query = main.prepare_cached(&format!(
                "SELECT * FROM cron_monitors WHERE project_id = ?1 AND slug > ?3 AND {only}
                ORDER BY slug LIMIT ?4"
            ))?;
            let key = (project, from, after, LISTED as i64 + 1);
            let found = query.query_map(key, read_monitor)?;
            let mut found: Vec<CronMonitor> = found.collect::<Result<_, _>>()?;
            let has_more = found.len() > LISTED;
            found.truncate(LISTED);
            let next = found.last().filter(|_| has_more);
            let next = next.map(|last| last.slug.clone());
            let monitors = found.into_iter().map(|monitor| {
                let (shown, left_out) = choose(main, monitor.id, start, ENVIRONMENTS_IN_LIST)?;
                let environments = shown.into_iter().map(|chosen| {
                    let timeline = Timeline::read(main, chosen.id, start)?;
                    Ok((environment(main, chosen)?, timeline))
                });
                Ok(ListedMonitor {
                    monitor,
                    environments: environments.collect::<Result<_, storage::Error>>()?,
                    more: left_out.len(),
                    more_with_failures: left_out.iter().filter(|it| it.has_failures).count(),
                })
            });
            Ok(Listed {
                monitors: monitors.collect::<Result<_, storage::Error>>()?,
                next,
                all,
                with_failures,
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
        let start = Timeline::start(self.clock.now());
        let find = move |main: &Transaction<'_>| {
            let Some(monitor) = find(main, project, id)? else {
                return Ok(None);
            };
            let (shown, _) = choose(main, monitor.id, start, MOST_ENVIRONMENTS)?;
            let environments = shown.into_iter().map(|chosen| environment(main, chosen));
            let environments = environments.collect::<Result<_, storage::Error>>()?;
            Ok(Some((monitor, environments)))
        };
        self.storage.read(find).await
    }

    /// What the list shows of `environment`.
    pub async fn timeline(&self, environment: &Environment) -> Result<Timeline, storage::Error> {
        let environment = environment.id;
        let start = Timeline::start(self.clock.now());
        let read = move |main: &Transaction<'_>| Timeline::read(main, environment, start);
        self.storage.read(read).await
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

/// The one of `project` with the id `id`, if there is one.
fn find(main: &Transaction<'_>, project: i64, id: i64) -> rusqlite::Result<Option<CronMonitor>> {
    let sql = "SELECT * FROM cron_monitors WHERE id = ?1 AND project_id = ?2";
    let mut query = main.prepare_cached(sql)?;
    query.query_row([id, project], read_monitor).optional()
}

/// An Environment that is to be read.
struct Chosen {
    id: i64,
    has_failures: bool,
}

/// Up to `most` Environments of `monitor` by name, and those that are left out. If there are more, the ones that had
/// failures after `start` are chosen first.
fn choose(
    main: &Transaction<'_>,
    monitor: i64,
    start: Timestamp,
    most: usize,
) -> Result<(Vec<Chosen>, Vec<Chosen>), storage::Error> {
    let mut find = main.prepare_cached(ENVIRONMENTS)?;
    let found = find.query_map([monitor, start.as_millisecond()], |row| {
        Ok(Chosen {
            id: row.get(0)?,
            has_failures: row.get(1)?,
        })
    })?;
    let found: Vec<Chosen> = found.collect::<Result<_, _>>()?;
    let failing = found.iter().filter(|it| it.has_failures).count();
    let mut room_for_others = most.saturating_sub(failing);
    let mut room_for_failing = most;
    Ok(found.into_iter().partition(|it| {
        let room = match it.has_failures {
            true => &mut room_for_failing,
            false => &mut room_for_others,
        };
        let has_room = *room > 0;
        *room = room.saturating_sub(1);
        has_room
    }))
}

fn environment(main: &Transaction<'_>, chosen: Chosen) -> Result<Environment, storage::Error> {
    let Chosen { id, has_failures } = chosen;
    let mut find = main.prepare_cached(
        "SELECT cron_environments.id, cron_environments.name, next_at, stopped_at,
            coalesce(users.name, stopped_by_name), users.id IS NULL
        FROM cron_environments
        LEFT JOIN members ON members.id = stopped_by
        LEFT JOIN users ON users.id = members.user_id
        WHERE cron_environments.id = ?1",
    )?;
    let found = find.query_row([id], |row| {
        let next_at: Option<i64> = row.get(2)?;
        let next_at = next_at.map(|next| timestamp(2, next)).transpose()?;
        let stopped = match row.get(3)? {
            Some(at) => {
                let actor = Actor {
                    name: row.get(4)?,
                    is_former: row.get(5)?,
                };
                Some((timestamp(3, at)?, actor))
            }
            None => None,
        };
        Ok((row.get(1)?, next_at, stopped))
    });
    let (name, next_at, stopped) = found?;
    let last = Position {
        started_at: i64::MAX,
        id: i64::MAX,
    };
    Ok(Environment {
        id,
        name,
        last_run: runs_after(main, id, last, 1)?.pop(),
        next_at,
        stopped,
        issue: events::issue_of(main, id)?,
        has_failures,
    })
}

/// What has become of a run, and how it ended if it did. Its `result`, `timing`, `is_too_long` and whether it has no
/// `limit_at` are in the columns from `first` on.
fn read_state(row: &Row<'_>, first: usize) -> rusqlite::Result<(State, Option<Outcome>)> {
    let result: Option<String> = row.get(first)?;
    let outcome = result.and_then(|result| Outcome::named(&result));
    let timing: String = row.get(first + 1)?;
    let state = match outcome {
        _ if row.get(first + 2)? => State::TooLong,
        Some(outcome) => State::Ended(outcome),
        None if timing == "missed" => State::Missed,
        None if row.get(first + 3)? => State::NoResult,
        None => State::InProgress,
    };
    Ok((state, outcome))
}

fn runs_after(
    main: &Transaction<'_>,
    environment: i64,
    after: Position,
    most: usize,
) -> Result<Vec<Run>, storage::Error> {
    let mut query = main.prepare_cached(
        "SELECT id, started_at, result, timing, is_too_long, limit_at IS NULL, took, due_at FROM runs
        WHERE cron_environment_id = ?1 AND (started_at, id) < (?2, ?3)
        ORDER BY started_at DESC, id DESC LIMIT ?4",
    )?;
    let values = [environment, after.started_at, after.id, most as i64];
    let runs = query.query_map(values, |row| {
        let (state, outcome) = read_state(row, 2)?;
        let timing: String = row.get(3)?;
        let due_at: Option<i64> = row.get(7)?;
        Ok(Run {
            id: row.get(0)?,
            due_at: due_at.map(|due| timestamp(7, due)).transpose()?,
            started_at: timestamp(1, row.get(1)?)?,
            state,
            is_late: timing == "late",
            has_ended: outcome.is_some(),
            took: row.get(6)?,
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

#[cfg(test)]
mod tests;
