//! What becomes of an Issue: whether it is open, resolved or muted, what changes that, and the history that says so.
//!
//! Everything that changes it, a person, an Event, a run of a job or the time, comes through [`change`], which also adds
//! to the history. Both are written in the transaction of whatever caused it. An Event that is processed again is known by then, and so
//! it reopens an Issue once, and counts once for a Mute.

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, types::Type};

use super::{
    EventId, State,
    failures::{self, Failure},
    mutes::{self, Moment, Mute},
    releases::{self, Release, Seen},
    summary,
};
use crate::{
    cron_monitors::Judgement,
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
    /// An Event from this Release or a later one reopens it. If there is none, any Event does, or enough failures in a
    /// row.
    Resolved(Option<Release>),
    /// Events change nothing, unless they are the volume that it waits for.
    Muted(Mute),
}

impl Status {
    pub fn state(&self) -> State {
        match self {
            Self::Open | Self::AwaitsRelease => State::Open,
            Self::Resolved(_) => State::Resolved,
            Self::Muted(_) => State::Muted,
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
    /// Release with its fix when someone resolves it once more, and so does one that awaits that Release. One that is
    /// muted in the same way goes on counting.
    pub fn is_changed_by(&self, action: Action) -> bool {
        match (action, self) {
            (Action::Open, Self::Open)
            | (Action::Resolve, Self::Resolved(_) | Self::AwaitsRelease)
            | (Action::ResolveInNextRelease, Self::AwaitsRelease) => false,
            (Action::ResolveIn(release), Self::Resolved(Some(fixed_in))) => fixed_in.id != release,
            (Action::Mute(mute), Self::Muted(now)) => mute != *now,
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
    /// If it is muted already, this takes the place of the other Mute.
    Mute(Mute),
}

impl Action {
    /// Whether it needs an Issue whose Events come from Releases.
    pub fn is_about_release(self) -> bool {
        matches!(self, Self::ResolveInNextRelease | Self::ResolveIn(_))
    }

    /// The state of an Issue that this has changed.
    pub fn leads_to(self) -> State {
        match self {
            Self::Open | Self::ResolveInNextRelease => State::Open,
            Self::Resolve | Self::ResolveIn(_) => State::Resolved,
            Self::Mute(_) => State::Muted,
        }
    }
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
    /// It is about a job, whose runs come from no Release, and cannot be resolved in one.
    HasNoReleases,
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
    /// It was resolved because nothing is expected any more of the job that it is about.
    ResolvedUnwatched(Unwatched),
    AwaitsRelease,
    Opened,
    Muted,
    /// The Issue is not muted any more. If it did not end by being resolved, it is open.
    MuteEnded(End),
    /// Those of a Label leave what has become of the Issue as it is.
    LabelAdded,
    LabelRemoved,
    /// It was taken off every Issue, because nobody is to use it any more.
    LabelDeleted,
}

/// Why nothing is expected of a job.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unwatched {
    /// A Member stopped expecting its runs, until the next Check-in.
    Stopped,
    /// Its Cron Monitor was deleted.
    Deleted,
}

/// Why a Mute ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    /// A Member wanted it to.
    ByHand,
    /// The Issue was resolved or set to be resolved, by a Member, or because its job was well or not watched when the time
    /// of the Mute had come. The entry that follows says how.
    Resolved,
    /// Its time had come.
    Time,
    /// So many Events had arrived.
    Volume,
}

impl Happening {
    const ALL: [Self; 15] = [
        Self::New,
        Self::Regression,
        Self::Resolved,
        Self::ResolvedUnwatched(Unwatched::Stopped),
        Self::ResolvedUnwatched(Unwatched::Deleted),
        Self::AwaitsRelease,
        Self::Opened,
        Self::Muted,
        Self::MuteEnded(End::ByHand),
        Self::MuteEnded(End::Resolved),
        Self::MuteEnded(End::Time),
        Self::MuteEnded(End::Volume),
        Self::LabelAdded,
        Self::LabelRemoved,
        Self::LabelDeleted,
    ];

    /// As the column `kind` has it.
    fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Regression => "regression",
            Self::Resolved => "resolved",
            Self::ResolvedUnwatched(Unwatched::Stopped) => "resolved_by_stopping",
            Self::ResolvedUnwatched(Unwatched::Deleted) => "resolved_by_deleting",
            Self::AwaitsRelease => "awaits_release",
            Self::Opened => "opened",
            Self::Muted => "muted",
            Self::MuteEnded(End::ByHand) => "mute_ended_by_hand",
            Self::MuteEnded(End::Resolved) => "mute_ended_by_resolving",
            Self::MuteEnded(End::Time) => "mute_ended_by_time",
            Self::MuteEnded(End::Volume) => "mute_ended_by_volume",
            Self::LabelAdded => "label_added",
            Self::LabelRemoved => "label_removed",
            Self::LabelDeleted => "label_deleted",
        }
    }

    /// Reads what the column `kind` has, in the column with the number `column`.
    pub(crate) fn stored(column: usize, name: &str) -> rusqlite::Result<Self> {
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
    /// As in [`Entry::label`].
    label: Option<&'a str>,
    now: Timestamp,
}

#[derive(Clone, Copy)]
enum Cause<'a> {
    Member(&'a Member),
    /// The Event in the row with this id.
    Event(i64),
    /// The next Release was seen.
    Release,
    /// This was found out about a run of the job that the Issue is about.
    Run(Judgement),
    /// It was due.
    Time,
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
    /// The Mute that began or ended.
    pub mute: Option<Mute>,
    /// What the Label was called that was added, removed or deleted.
    pub label: Option<String>,
    /// What was found out about a run, if that caused it. A success means that the job is well again.
    pub judgement: Option<Judgement>,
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

/// Does what `member` wants with an Issue, if it is still as they saw it. A Mute counts Events from `moment` on.
pub fn act(
    main: &Transaction<'_>,
    target: Target,
    action: Action,
    member: &Member,
    moment: Moment,
) -> Result<Outcome, storage::Error> {
    let Target { project, issue, .. } = target;
    let Some((status, revision)) = read(main, project, issue)? else {
        return Ok(Outcome::Gone);
    };
    if revision != target.revision {
        return Ok(Outcome::Stale);
    }
    let is_about_job = failures::is_about_job(main, issue)?;
    if is_about_job && action.is_about_release() {
        return Ok(Outcome::HasNoReleases);
    }
    if !status.is_changed_by(action) {
        return Ok(Outcome::Unchanged);
    }
    let (happening, to) = match action {
        Action::Open if matches!(status, Status::Muted(_)) => {
            (Happening::MuteEnded(End::ByHand), Status::Open)
        }
        Action::Open => (Happening::Opened, Status::Open),
        // Any failure can reopen it.
        Action::Resolve if is_about_job => (Happening::Resolved, Status::Resolved(None)),
        Action::Resolve => {
            let highest = releases::highest(main, project, 1)?.pop();
            (Happening::Resolved, Status::Resolved(highest))
        }
        Action::ResolveInNextRelease => (Happening::AwaitsRelease, Status::AwaitsRelease),
        Action::ResolveIn(release) => match releases::find(main, project, release)? {
            Some(release) => (Happening::Resolved, Status::Resolved(Some(release))),
            None => return Ok(Outcome::Gone),
        },
        Action::Mute(mute) => (Happening::Muted, Status::Muted(mute)),
    };
    let entry = NewEntry {
        happening,
        cause: Cause::Member(member),
        release: to.fixed_in(),
        label: None,
        now: moment.now,
    };
    change(main, issue, &to, entry)?;
    if let Status::Muted(mute) = to {
        mutes::start(main, issue, mute, moment)?;
    }
    Ok(Outcome::Changed)
}

/// An Event that was just stored.
pub struct Stored<'a> {
    pub project: i64,
    pub issue: i64,
    /// The id of its row.
    pub row: i64,
    /// The id of the envelope that it came in, and when that arrived.
    pub arrival: (i64, Timestamp),
    /// Whether it is the first of its Issue.
    pub is_first: bool,
    /// The Release that it came from.
    pub seen: Option<&'a Seen>,
}

/// Changes what follows from an Event: if its Release is the next one, the Issues that await that are resolved, and
/// then its own Issue may be reopened, even if it was one of those. If it is muted until a volume, the Event is counted.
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
        label: None,
        now,
    };
    let this = Cause::Event(event.row);
    if event.is_first {
        record(main, event.issue, entry(Happening::New, this), None)?;
    }
    if let Some(next) = event.seen.filter(|seen| seen.is_next) {
        let fixed = Status::Resolved(Some(next.release.clone()));
        for issue in awaiting_release(main, event.project)? {
            let entry = entry(Happening::Resolved, Cause::Release);
            change(main, issue, &fixed, entry)?;
        }
    }
    let reopens = match read(main, event.project, event.issue)? {
        Some((Status::Resolved(fixed_in), _)) => {
            let is_regression = match (fixed_in, release) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(fix), Some(release)) => releases::is_at_or_after(main, release, fix.id)?,
            };
            is_regression.then_some(Happening::Regression)
        }
        Some((Status::Muted(Mute::UntilVolume(volume)), _)) => {
            let is_reached = mutes::count(main, event.issue, volume, event.arrival)?;
            is_reached.then_some(Happening::MuteEnded(End::Volume))
        }
        _ => None,
    };
    if let Some(happening) = reopens {
        if happening == Happening::Regression {
            summary::add_regression(main, event.issue, event.arrival.1)?;
        }
        change(main, event.issue, &Status::Open, entry(happening, this))?;
    }
    Ok(())
}

/// Says that `issue`, which was just created, is new because of `failure`.
pub(super) fn start_with_failure(
    main: &Transaction<'_>,
    issue: i64,
    failure: &Failure<'_>,
) -> rusqlite::Result<()> {
    let entry = about_run(Happening::New, failure.judgement, failure.at);
    record(main, issue, entry, None)
}

/// Changes what follows from `failure` for `issue`, which is about its job: if there are enough in a row, it is reopened,
/// also if a person resolved it. If it is muted until a volume, the failure is counted.
pub(super) fn follow_failure(
    main: &Transaction<'_>,
    issue: i64,
    failure: &Failure<'_>,
) -> Result<(), storage::Error> {
    let happening = match read(main, failure.project, issue)? {
        Some((Status::Resolved(_), _)) if failure.are_enough => {
            summary::add_regression(main, issue, failure.at)?;
            Happening::Regression
        }
        Some((Status::Muted(Mute::UntilVolume(volume)), _)) if failure.is_another_run => {
            // It may be in no envelope, so only its time says whether it came after the Mute.
            if !mutes::count(main, issue, volume, (i64::MAX, failure.at))? {
                return Ok(());
            }
            Happening::MuteEnded(End::Volume)
        }
        _ => return Ok(()),
    };
    let entry = about_run(happening, failure.judgement, failure.at);
    Ok(change(main, issue, &Status::Open, entry)?)
}

/// Resolves `issue`, as the job that it is about is well again.
pub(super) fn recover(main: &Transaction<'_>, issue: i64, at: Timestamp) -> rusqlite::Result<()> {
    let entry = about_run(Happening::Resolved, Judgement::Succeeded, at);
    change(main, issue, &Status::Resolved(None), entry)
}

fn about_run(happening: Happening, judgement: Judgement, at: Timestamp) -> NewEntry<'static> {
    NewEntry {
        happening,
        cause: Cause::Run(judgement),
        release: None,
        label: None,
        now: at,
    }
}

/// Resolves `issue`, as nothing is expected any more of the job that it is about. If it was `member` who did something to
/// it, the history names them.
pub(super) fn resolve_unwatched(
    main: &Transaction<'_>,
    issue: i64,
    why: Unwatched,
    member: Option<&Member>,
    now: Timestamp,
) -> rusqlite::Result<()> {
    let entry = NewEntry {
        happening: Happening::ResolvedUnwatched(why),
        cause: member.map_or(Cause::Time, Cause::Member),
        release: None,
        label: None,
        now,
    };
    change(main, issue, &Status::Resolved(None), entry)
}

/// Opens `issue`, whose Mute was over at `at`. If it is about a job that is well by then, or of which nothing is expected,
/// it is resolved instead.
pub(super) fn end_mute(main: &Transaction<'_>, issue: i64, at: Timestamp) -> rusqlite::Result<()> {
    if let Some(job) = failures::job(main, issue)? {
        if job.is_well() {
            return recover(main, issue, at);
        }
        if let Some(why) = job.unwatched() {
            return resolve_unwatched(main, issue, why, None, at);
        }
    }
    let entry = NewEntry {
        happening: Happening::MuteEnded(End::Time),
        cause: Cause::Time,
        release: None,
        label: None,
        now: at,
    };
    change(main, issue, &Status::Open, entry)
}

/// Adds to the history of `issue` what `member` did with the Label called `label`.
pub(super) fn record_label(
    main: &Transaction<'_>,
    issue: i64,
    happening: Happening,
    label: &str,
    member: &Member,
    now: Timestamp,
) -> rusqlite::Result<()> {
    let entry = NewEntry {
        happening,
        cause: Cause::Member(member),
        release: None,
        label: Some(label),
        now,
    };
    record(main, issue, entry, None)
}

/// The one place that changes what has become of an Issue, and says so in its history. If it was muted, that ends, and
/// the history says this too.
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
    let ended = mutes::remove(main, issue)?;
    let mute = match (entry.happening, to) {
        (Happening::MuteEnded(_), _) => ended,
        (_, Status::Muted(mute)) => Some(*mute),
        _ => {
            if ended.is_some() {
                let end = NewEntry {
                    happening: Happening::MuteEnded(End::Resolved),
                    release: None,
                    ..entry
                };
                record(main, issue, end, ended)?;
            }
            None
        }
    };
    record(main, issue, entry, mute)
}

fn record(
    main: &Transaction<'_>,
    issue: i64,
    entry: NewEntry<'_>,
    mute: Option<Mute>,
) -> rusqlite::Result<()> {
    let (event, member, judgement) = match entry.cause {
        Cause::Member(member) => (None, Some(member), None),
        Cause::Event(event) => (Some(event), None, None),
        Cause::Run(judgement) => (None, None, Some(judgement.name())),
        Cause::Release | Cause::Time => (None, None, None),
    };
    let (until, events, seconds) = mute.map(Mute::columns).unwrap_or_default();
    main.prepare_cached(
        "INSERT INTO issue_history (organisation_id, issue_id, kind, happened_at, event, release,
            member_id, member_name, until_at, events, window_seconds, label, judgement)
        SELECT organisation_id, id, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12
        FROM issues WHERE id = ?1",
    )?
    .execute((
        issue,
        entry.happening.name(),
        entry.now.as_millisecond(),
        event,
        entry.release,
        member.map(|member| member.id),
        member.map(|member| &member.user.name),
        until,
        events,
        seconds,
        entry.label,
        judgement,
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
            coalesce(users.name, member_name), users.id IS NULL,
            until_at, entry.events, window_seconds, entry.label, judgement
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
        let happening = Happening::stored(1, &row.get::<_, String>(1)?)?;
        let mute = match happening {
            Happening::Muted | Happening::MuteEnded(_) => Some(Mute::stored(row, 7)?),
            _ => None,
        };
        let judgement: Option<String> = row.get(11)?;
        let judgement = judgement.map(|name| Judgement::stored(11, &name));
        let entry = Entry {
            happening,
            happened_at: timestamp(2, row.get(2)?)?,
            event: row.get::<_, Option<EventId>>(3)?.map(|id| hex(&id)),
            release: row.get(4)?,
            member,
            mute,
            label: row.get(10)?,
            judgement: judgement.transpose()?,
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
        "SELECT state, awaits_release, releases.id, releases.name, until_at, events, window_seconds,
            revision
        FROM issues
        LEFT JOIN releases ON releases.id = fixed_in
        LEFT JOIN mutes ON mutes.issue_id = issues.id
        WHERE issues.id = ?1 AND issues.project_id = ?2",
    )?;
    let found = query.query_row((issue, project), |row| Ok((status(row, 0)?, row.get(7)?)));
    found.optional()
}

/// Reads the status in seven columns from `first` on: the state, whether it awaits a Release, the id and the name of
/// the Release with the fix, and the three of a [`Mute`].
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
        State::Muted => Status::Muted(Mute::stored(row, first + 4)?),
    })
}
