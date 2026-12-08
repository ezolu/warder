//! What becomes of an Issue: whether it is open or resolved, what changes that, and the history that says so.
//!
//! Everything that changes it, a person or an Event, comes through [`change`], which also adds to the history. Both are
//! written in the transaction of whatever caused it. An Event that is processed again is known by then, and so it
//! reopens an Issue once.

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, types::Type};

use super::{
    EventId, State,
    releases::{self, Release, Seen},
};
use crate::{
    people::{Member, hex},
    storage::{self, timestamp},
};

/// How many entries of a history are read together.
const ENTRIES: usize = 50;

/// What has become of an Issue, with what could change it by itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Open,
    /// It is open, and will be resolved when a Release is seen that is newer than all others.
    AwaitsRelease,
    /// An Event from this Release or a later one reopens it. If there is none, any Event does.
    Resolved(Option<Release>),
    Muted,
}

impl Status {
    pub fn state(&self) -> State {
        match self {
            Self::Open | Self::AwaitsRelease => State::Open,
            Self::Resolved(_) => State::Resolved,
            Self::Muted => State::Muted,
        }
    }

    /// The id of the Release with the fix.
    fn fixed_in(&self) -> Option<i64> {
        match self {
            Self::Resolved(Some(release)) => Some(release.id),
            _ => None,
        }
    }

    /// Whether `action` would make a difference. One that would not is skipped. An Issue that is resolved keeps the
    /// Release with its fix when someone resolves it once more, and so does one that awaits that Release.
    pub fn is_changed_by(&self, action: Action) -> bool {
        match (action, self) {
            (Action::Open, Self::Open)
            | (Action::Resolve, Self::Resolved(_) | Self::AwaitsRelease)
            | (Action::ResolveInNextRelease, Self::AwaitsRelease) => false,
            (Action::ResolveIn(release), Self::Resolved(Some(fixed_in))) => fixed_in.id != release,
            _ => true,
        }
    }
}

/// What a person can do with an Issue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Open,
    /// The fix is in the highest Release that is known.
    Resolve,
    ResolveInNextRelease,
    /// The fix is in the Release with this id.
    ResolveIn(i64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Changed,
    /// The Issue was like that already.
    Unchanged,
    /// Something else changed it since the person saw it.
    Stale,
    /// There is no such Issue, or no such Release.
    Gone,
}

/// An Issue as a person saw it.
#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub project: i64,
    pub issue: i64,
    pub revision: i64,
}

/// What can happen to an Issue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Happening {
    New,
    Regression,
    Resolved,
    AwaitsRelease,
    Opened,
}

impl Happening {
    const ALL: [Self; 5] = [
        Self::New,
        Self::Regression,
        Self::Resolved,
        Self::AwaitsRelease,
        Self::Opened,
    ];

    /// As the column `kind` has it.
    fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Regression => "regression",
            Self::Resolved => "resolved",
            Self::AwaitsRelease => "awaits_release",
            Self::Opened => "opened",
        }
    }

    fn stored(column: usize, name: &str) -> rusqlite::Result<Self> {
        let found = Self::ALL.into_iter().find(|it| it.name() == name);
        found.ok_or_else(|| {
            let error = format!("{name} is nothing that happens to an Issue").into();
            rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
        })
    }
}

/// What is added to a history.
#[derive(Clone, Copy)]
struct NewEntry<'a> {
    happening: Happening,
    cause: Cause<'a>,
    /// The id of the Release that [`Entry::release`] has the name of.
    release: Option<i64>,
    now: Timestamp,
}

#[derive(Clone, Copy)]
enum Cause<'a> {
    Member(&'a Member),
    /// The Event in the row with this id.
    Event(i64),
    /// The next Release was seen.
    Release,
}

/// One line of the history of an Issue.
#[derive(Clone, Debug)]
pub struct Entry {
    pub happening: Happening,
    pub happened_at: Timestamp,
    /// The id of the Event that caused it, in hex, if that is still kept.
    pub event: Option<String>,
    /// The name of the Release that the Event came from or, for an Issue that was resolved, that has the fix.
    pub release: Option<String>,
    /// Who did it, if it was a person.
    pub member: Option<Actor>,
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub name: String,
    /// Whether they have left the Organisation.
    pub is_former: bool,
}

/// A part of the history of an Issue, the last first.
#[derive(Clone, Debug)]
pub struct History {
    pub entries: Vec<Entry>,
    /// What to read the part before this one with, if there is more.
    pub rest: Option<i64>,
}

/// Does what `member` wants with an Issue, if it is still as they saw it.
pub fn act(
    main: &Transaction<'_>,
    target: Target,
    action: Action,
    member: &Member,
    now: Timestamp,
) -> Result<Outcome, storage::Error> {
    let Target { project, issue, .. } = target;
    let Some((status, revision)) = read(main, project, issue)? else {
        return Ok(Outcome::Gone);
    };
    if revision != target.revision {
        return Ok(Outcome::Stale);
    }
    if !status.is_changed_by(action) {
        return Ok(Outcome::Unchanged);
    }
    let (happening, to) = match action {
        Action::Open => (Happening::Opened, Status::Open),
        Action::Resolve => {
            let highest = releases::highest(main, project, 1)?.pop();
            (Happening::Resolved, Status::Resolved(highest))
        }
        Action::ResolveInNextRelease => (Happening::AwaitsRelease, Status::AwaitsRelease),
        Action::ResolveIn(release) => match releases::find(main, project, release)? {
            Some(release) => (Happening::Resolved, Status::Resolved(Some(release))),
            None => return Ok(Outcome::Gone),
        },
    };
    let entry = NewEntry {
        happening,
        cause: Cause::Member(member),
        release: to.fixed_in(),
        now,
    };
    change(main, issue, &to, entry)?;
    Ok(Outcome::Changed)
}

/// An Event that was just stored.
pub struct Stored<'a> {
    pub project: i64,
    pub issue: i64,
    /// The id of its row.
    pub row: i64,
    /// Whether it is the first of its Issue.
    pub is_first: bool,
    /// The Release that it came from.
    pub seen: Option<&'a Seen>,
}

/// Changes what follows from an Event: if its Release is the next one, the Issues that await that are resolved, and
/// then its own Issue may be reopened, even if it was one of those.
pub fn follow(
    main: &Transaction<'_>,
    event: &Stored<'_>,
    now: Timestamp,
) -> Result<(), storage::Error> {
    let release = event.seen.map(|seen| seen.release.id);
    let entry = |happening, cause| NewEntry {
        happening,
        cause,
        release,
        now,
    };
    let this = Cause::Event(event.row);
    if event.is_first {
        record(main, event.issue, entry(Happening::New, this))?;
    }
    if let Some(next) = event.seen.filter(|seen| seen.is_next) {
        let fixed = Status::Resolved(Some(next.release.clone()));
        for issue in awaiting_release(main, event.project)? {
            let entry = entry(Happening::Resolved, Cause::Release);
            change(main, issue, &fixed, entry)?;
        }
    }
    let Some((Status::Resolved(fixed_in), _)) = read(main, event.project, event.issue)? else {
        return Ok(());
    };
    let is_regression = match (fixed_in, release) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(fixed_in), Some(release)) => releases::is_at_or_after(main, release, fixed_in.id)?,
    };
    if is_regression {
        let entry = entry(Happening::Regression, this);
        change(main, event.issue, &Status::Open, entry)?;
    }
    Ok(())
}

/// The one place that changes what has become of an Issue, and says so in its history.
fn change(
    main: &Transaction<'_>,
    issue: i64,
    to: &Status,
    entry: NewEntry<'_>,
) -> rusqlite::Result<()> {
    main.prepare_cached(
        "UPDATE issues SET state = ?2, awaits_release = ?3, fixed_in = ?4, revision = revision + 1
        WHERE id = ?1",
    )?
    .execute((
        issue,
        to.state().name(),
        *to == Status::AwaitsRelease,
        to.fixed_in(),
    ))?;
    record(main, issue, entry)
}

fn record(main: &Transaction<'_>, issue: i64, entry: NewEntry<'_>) -> rusqlite::Result<()> {
    let (event, member) = match entry.cause {
        Cause::Member(member) => (None, Some(member)),
        Cause::Event(event) => (Some(event), None),
        Cause::Release => (None, None),
    };
    main.prepare_cached(
        "INSERT INTO issue_history (organisation_id, issue_id, kind, happened_at, event, release,
            member_id, member_name)
        SELECT organisation_id, id, ?2, ?3, ?4, ?5, ?6, ?7 FROM issues WHERE id = ?1",
    )?
    .execute((
        issue,
        entry.happening.name(),
        entry.now.as_millisecond(),
        event,
        entry.release,
        member.map(|member| member.id),
        member.map(|member| &member.user.name),
    ))?;
    Ok(())
}

/// The history of `issue` up to the entry before the one with the id `before`, or up to the last.
pub fn history(
    main: &Transaction<'_>,
    issue: i64,
    before: Option<i64>,
) -> Result<History, storage::Error> {
    // Someone who is still a Member is called what they are called now.
    let mut query = main.prepare_cached(
        "SELECT entry.id, kind, entry.happened_at, events.event_id, releases.name,
            coalesce(users.name, member_name), users.id IS NULL
        FROM issue_history AS entry
        LEFT JOIN events ON events.id = entry.event
        LEFT JOIN releases ON releases.id = entry.release
        LEFT JOIN members ON members.id = entry.member_id
        LEFT JOIN users ON users.id = members.user_id
        WHERE entry.issue_id = ?1 AND entry.id < ?2
        ORDER BY entry.id DESC LIMIT ?3",
    )?;
    let key = (issue, before.unwrap_or(i64::MAX), ENTRIES as i64 + 1);
    let entries = query.query_map(key, |row| {
        let member = match row.get(5)? {
            Some(name) => Some(Actor {
                name,
                is_former: row.get(6)?,
            }),
            None => None,
        };
        let entry = Entry {
            happening: Happening::stored(1, &row.get::<_, String>(1)?)?,
            happened_at: timestamp(2, row.get(2)?)?,
            event: row.get::<_, Option<EventId>>(3)?.map(|id| hex(&id)),
            release: row.get(4)?,
            member,
        };
        Ok((row.get(0)?, entry))
    })?;
    let mut entries: Vec<(i64, Entry)> = entries.collect::<Result<_, _>>()?;
    let has_more = entries.len() > ENTRIES;
    entries.truncate(ENTRIES);
    Ok(History {
        rest: entries.last().filter(|_| has_more).map(|(id, _)| *id),
        entries: entries.into_iter().map(|(_, entry)| entry).collect(),
    })
}

pub(super) const AWAITING_RELEASE: &str =
    "SELECT id FROM issues WHERE project_id = ?1 AND awaits_release = 1 ORDER BY id";

fn awaiting_release(main: &Transaction<'_>, project: i64) -> rusqlite::Result<Vec<i64>> {
    let mut query = main.prepare_cached(AWAITING_RELEASE)?;
    let issues = query.query_map([project], |row| row.get(0))?;
    issues.collect()
}

/// The status and the revision of an Issue, if it is one of `project`.
fn read(
    main: &Transaction<'_>,
    project: i64,
    issue: i64,
) -> rusqlite::Result<Option<(Status, i64)>> {
    let mut query = main.prepare_cached(
        "SELECT state, awaits_release, releases.id, releases.name, revision
        FROM issues LEFT JOIN releases ON releases.id = fixed_in
        WHERE issues.id = ?1 AND issues.project_id = ?2",
    )?;
    let found = query.query_row((issue, project), |row| Ok((status(row, 0)?, row.get(4)?)));
    found.optional()
}

/// Reads the status in four columns from `first` on: the state, whether it awaits a Release, and the id and the name of
/// the Release with the fix.
pub(super) fn status(row: &rusqlite::Row<'_>, first: usize) -> rusqlite::Result<Status> {
    let state = State::stored(first, &row.get::<_, String>(first)?)?;
    let fixed_in = match row.get(first + 2)? {
        Some(id) => Some(Release {
            id,
            name: row.get(first + 3)?,
        }),
        None => None,
    };
    Ok(match state {
        State::Open if row.get(first + 1)? => Status::AwaitsRelease,
        State::Open => Status::Open,
        State::Resolved => Status::Resolved(fixed_in),
        State::Muted => Status::Muted,
    })
}
