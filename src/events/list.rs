//! The lists of Issues, the one that was seen last first, and the search in them.
//!
//! **Pages.** A list goes on from a [`Position`]. Meanwhile new Events come, and the Issues that get them move to
//! the top, past whoever reads on. So a position also says which Event was the last when the first page was
//! opened, and each Issue keeps the place that it had then: for one that got Events since, that is worked out from
//! those it had before. Issues that are new since then are only in a list that is opened anew.
//!
//! **Search.** There are two ways to find the Issues that a search is true of. One goes down the list and asks the
//! index about each Issue, which is quick if many match. The other has the index name every Issue that matches,
//! and is quick if few do. Nobody knows before which it is, so both take steps in turn until one has the page. If
//! `m` of `n` Issues match, that looks at about `m` Issues or at 50 × `n` ÷ `m`, whichever is less.

use std::{
    collections::{BTreeSet, BinaryHeap, VecDeque},
    fmt,
    str::FromStr,
};

use rusqlite::{
    OptionalExtension, Row, Transaction, params_from_iter,
    types::{Type, Value},
};

use super::{
    Issue,
    failures::{self, LAST_FAILURE_BEFORE},
    index::{self, Within},
    search::Search,
    storing::ENVIRONMENT,
    summary::{self, Had, Period},
};
use crate::{projects::Project, storage};

/// How many Issues a page has.
pub const LISTED: usize = 50;

/// How many names a filter offers.
const OFFERED: usize = 100;

/// How many Issues of one kind are read from the database together.
const READ_TOGETHER: usize = 64;

/// How many Issues the first way asks about in one step, each with a query of its own.
const ASKED_TOGETHER: usize = 32;

/// How many Events the second way reads in one step, which takes about as long.
const MATCHES_TOGETHER: i64 = 2048;

/// After how many Events of the same Issue it skips the rest of them. That takes a new query, which costs about as
/// much as reading so many.
const MATCHES_OF_ONE: i64 = 64;

/// What has become of an Issue, as the column `state` has it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Open,
    Resolved,
    Muted,
}

impl State {
    pub const ALL: [Self; 3] = [Self::Open, Self::Resolved, Self::Muted];

    pub fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Muted => "muted",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.name() == name)
    }

    /// Reads the state in the column with the number `column`.
    pub(super) fn stored(column: usize, name: &str) -> rusqlite::Result<Self> {
        Self::named(name).ok_or_else(|| {
            let error = format!("{name} is no state of an Issue").into();
            rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
        })
    }
}

/// Which Issues to list.
#[derive(Clone, Debug)]
pub struct Wanted {
    /// Those of any state if it is `None`.
    pub state: Option<State>,
    /// Only those that have the Label with this id.
    pub label: Option<i64>,
    /// Only those that had this in this time, whatever came later.
    pub had: Option<(Had, Period)>,
    pub search: Search,
    /// The last Issue of the page before.
    pub after: Option<Position>,
}

/// Where a page of a list ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    /// The id of the Event that was stored last when the first page was opened.
    opened: i64,
    place: Place,
}

/// The place of an Issue in a list: when it was last seen, and its id, which decides between those that were seen
/// at the same time. Higher ones come first.
type Place = (i64, i64);

impl fmt::Display for Position {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (last_seen_at, issue) = self.place;
        write!(formatter, "{}.{last_seen_at}.{issue}", self.opened)
    }
}

impl FromStr for Position {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let mut numbers = text.split('.').map(|it| it.parse().map_err(|_| ()));
        let mut next = || numbers.next().unwrap_or(Err(()));
        let (opened, last_seen_at, issue) = (next()?, next()?, next()?);
        match numbers.next() {
            None => Ok(Self {
                opened,
                place: (last_seen_at, issue),
            }),
            Some(_) => Err(()),
        }
    }
}

/// One page of a list.
#[derive(Clone, Debug)]
pub struct Listed {
    pub issues: Vec<Issue>,
    /// Where the next page goes on, if there is more.
    pub rest: Option<Position>,
    /// Whether there is any Issue that the same list could have with another search and state.
    pub has_any: bool,
}

/// The page of the Issues of `projects` that comes next, if all of them belong to one Organisation.
pub fn list(
    main: &Transaction<'_>,
    projects: &[Project],
    wanted: &Wanted,
) -> Result<Listed, storage::Error> {
    if projects.is_empty() {
        return Ok(Listed {
            issues: Vec::new(),
            rest: None,
            has_any: false,
        });
    }
    let opened = match wanted.after {
        Some(position) => position.opened,
        None => last_event(main)?,
    };
    let states = match &wanted.state {
        Some(state) => std::slice::from_ref(state),
        None => &State::ALL,
    };
    let list = List {
        main,
        projects,
        states,
        label: wanted.label,
        had: wanted.had,
        opened,
        after: wanted.after.map(|position| position.place),
    };
    let mut places = match wanted.had {
        Some((Had::Regression, period)) => list.regressed(period, &wanted.search)?,
        _ if wanted.search.is_empty() => list.unsearched()?,
        _ => list.searched(&wanted.search)?,
    };
    let rest = (places.len() > LISTED).then(|| Position {
        opened,
        place: places[LISTED - 1],
    });
    places.truncate(LISTED);
    let issues = places
        .iter()
        .map(|(_, id)| super::read_issue(main, *id))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_any = !issues.is_empty() || has_any(main, projects)?;
    Ok(Listed {
        issues,
        rest,
        has_any,
    })
}

fn last_event(main: &Transaction<'_>) -> rusqlite::Result<i64> {
    let mut query = main.prepare_cached("SELECT seq FROM sqlite_sequence WHERE name = 'events'")?;
    let last = query.query_row([], |row| row.get(0)).optional()?;
    Ok(last.unwrap_or_default())
}

fn has_any(main: &Transaction<'_>, projects: &[Project]) -> rusqlite::Result<bool> {
    let mut query = main.prepare_cached("SELECT 1 FROM issues WHERE project_id = ?1 LIMIT 1")?;
    for project in projects {
        if query.exists([project.id])? {
            return Ok(true);
        }
    }
    Ok(false)
}

struct List<'a> {
    main: &'a Transaction<'a>,
    projects: &'a [Project],
    states: &'a [State],
    label: Option<i64>,
    had: Option<(Had, Period)>,
    /// As in [`Position`].
    opened: i64,
    after: Option<Place>,
}

impl List<'_> {
    /// The next places, and one more if the list goes on after the page.
    fn unsearched(&self) -> Result<Vec<Place>, storage::Error> {
        let mut down = Down::start(self)?;
        let mut page = Vec::new();
        while page.len() <= LISTED
            && let Some(place) = down.next()?
        {
            page.push(place);
        }
        Ok(page)
    }

    /// The same for those that `search` is true of.
    fn searched(&self, search: &Search) -> Result<Vec<Place>, storage::Error> {
        let mut down = Down::start(self)?;
        let mut matches = Matches::start(self, search);
        let mut page = Vec::new();
        loop {
            for _ in 0..ASKED_TOGETHER {
                let Some(place) = down.next()? else {
                    return Ok(page);
                };
                if self.matches(search, place.1)? {
                    page.push(place);
                }
                if page.len() > LISTED {
                    return Ok(page);
                }
            }
            if let Some(issues) = matches.step()? {
                return self.places(&issues);
            }
        }
    }

    /// The same for those that also had a Regression in `period`. There are never many: someone has to resolve an Issue
    /// before each.
    fn regressed(&self, period: Period, search: &Search) -> Result<Vec<Place>, storage::Error> {
        let mut issues = BTreeSet::new();
        for project in self.projects {
            for (_, issue) in summary::regressed(self.main, project.id, period)? {
                if search.is_empty() || self.matches(search, issue)? {
                    issues.insert(issue);
                }
            }
        }
        self.places(&issues)
    }

    /// Whether `search` is true of an Event of `issue`.
    fn matches(&self, search: &Search, issue: i64) -> rusqlite::Result<bool> {
        let mut query = self
            .main
            .prepare_cached("SELECT 1 FROM event_index WHERE event_index MATCH ?1 LIMIT 1")?;
        query.exists([index::query(search, Within::Issue(issue))])
    }

    /// The next places, if the list has no other Issues than `issues`.
    fn places(&self, issues: &BTreeSet<i64>) -> Result<Vec<Place>, storage::Error> {
        let mut query = self.main.prepare_cached(
            "SELECT project_id, state, last_seen_at, last_event, first_seen_at FROM issues WHERE id = ?1",
        )?;
        let mut places = Vec::new();
        for id in issues {
            let found = query.query_row([id], |row| {
                let state = State::stored(1, &row.get::<_, String>(1)?)?;
                let seen = (row.get(4)?, row.get(2)?);
                Ok((row.get::<_, i64>(0)?, state, seen, row.get(3)?))
            });
            let Some((project, state, seen, last_event)) = found.optional()? else {
                continue;
            };
            if self.projects.iter().any(|it| it.id == project)
                && self.states.contains(&state)
                && self.has_label(*id)?
                && self.had(*id, seen)?
                && let Some(place) = self.place((seen.1, *id), last_event)?
                && self.is_next(place)
            {
                places.push(place);
            }
        }
        places.sort_unstable_by(|one, other| other.cmp(one));
        places.truncate(LISTED + 1);
        Ok(places)
    }

    /// Whether `issue` has the Label that the list is for.
    fn has_label(&self, issue: i64) -> rusqlite::Result<bool> {
        let Some(label) = self.label else {
            return Ok(true);
        };
        let sql = "SELECT 1 FROM issue_labels WHERE issue_id = ?1 AND label_id = ?2";
        self.main.prepare_cached(sql)?.exists([issue, label])
    }

    /// Whether `issue`, which was first and last seen at `seen`, had what the list is for. [`part`] asks the same.
    fn had(&self, issue: i64, (first_seen_at, last_seen_at): (i64, i64)) -> rusqlite::Result<bool> {
        let Some((had, period)) = self.had else {
            return Ok(true);
        };
        let (start, end) = period.stored();
        match had {
            Had::Start => Ok((start..end).contains(&first_seen_at)),
            Had::Event if failures::is_about_job(self.main, issue)? => Ok(false),
            Had::Event if last_seen_at < end => Ok(last_seen_at >= start),
            Had::Event => {
                let sql = "SELECT 1 FROM events
                    WHERE issue_id = ?1 AND happened_at >= ?2 AND happened_at < ?3";
                self.main.prepare_cached(sql)?.exists((issue, start, end))
            }
            // Only those come here that did.
            Had::Regression => Ok(true),
        }
    }

    fn sql(&self, read: Read) -> String {
        part(read, self.label.is_some(), self.had.map(|(had, _)| had))
    }

    /// The values for [`part`]. SQLite takes no more than up to the last that the query has.
    fn key(&self, project: i64, state: State, place: Place, last: i64) -> Vec<Value> {
        let mut key: Vec<Value> = vec![
            project.into(),
            state.name().to_owned().into(),
            place.0.into(),
            place.1.into(),
            last.into(),
        ];
        if self.label.is_some() || self.had.is_some() {
            key.push(self.label.into());
        }
        if let Some((_, period)) = self.had {
            let (start, end) = period.stored();
            key.extend([start.into(), end.into()]);
        }
        key
    }

    /// Whether the pages before this one do not have `place`.
    fn is_next(&self, place: Place) -> bool {
        self.after.is_none_or(|after| place < after)
    }

    /// The place that an Issue had when the first page was opened, if it is at `now` and got its last Event with
    /// the id `last_event`. It can only have been further down. `None` if there was no such Issue.
    fn place(&self, now: Place, last_event: i64) -> Result<Option<Place>, storage::Error> {
        if last_event <= self.opened {
            return Ok(Some(now));
        }
        let (_, issue) = now;
        let last_before = |sql| {
            let mut query = self.main.prepare_cached(sql)?;
            let found = query.query_row((issue, self.opened), |row| row.get(0));
            found.optional()
        };
        if let Some(last_seen_at) = last_before(LAST_BEFORE)? {
            return Ok(Some((last_seen_at, issue)));
        }
        let mut query = self
            .main
            .prepare_cached("SELECT first_event, left_at FROM issues WHERE id = ?1")?;
        let read = |row: &Row<'_>| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?));
        let (first_event, left_at) = query.query_row([issue], read)?;
        if first_event > self.opened {
            return Ok(None);
        }
        // The Issue of a Cron Monitor has failures instead. Some may be from before it was created.
        if let Some(last_seen_at) = last_before(LAST_FAILURE_BEFORE)? {
            return Ok(Some((last_seen_at, issue)));
        }
        // All that it had then are deleted, as they were too old.
        Ok(Some((left_at.unwrap_or(now.0).min(now.0), issue)))
    }
}

/// When the last Event of an Issue happened, of those that had been stored by then.
pub(super) const LAST_BEFORE: &str = "SELECT happened_at FROM events
    WHERE issue_id = ?1 AND id <= ?2 ORDER BY happened_at DESC, id DESC LIMIT 1";

/// Goes down the list, one Issue after the other.
struct Down<'a> {
    list: &'a List<'a>,
    parts: Vec<Part>,
    /// The next of each part, and those that moved up since the first page was opened. The highest place comes
    /// first.
    next: BinaryHeap<Candidate>,
}

/// The Issues of one Project in one state, with the Label if the list is for one, which the database has in order.
struct Part {
    project: i64,
    state: State,
    read: VecDeque<(Place, i64)>,
    /// Where to go on reading, or `None` at the end.
    below: Option<Place>,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Candidate {
    place: Place,
    from: Source,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Source {
    /// It got Events since, and this is its place from before them.
    Before,
    /// It is the next of the part with this number. Its place is that of now.
    Part { number: usize, last_event: i64 },
}

impl<'a> Down<'a> {
    fn start(list: &'a List<'a>) -> Result<Self, storage::Error> {
        let mut down = Self {
            list,
            parts: Vec::new(),
            next: BinaryHeap::new(),
        };
        for project in list.projects {
            for state in list.states {
                if let Some(after) = list.after {
                    down.add_moved(project.id, *state, after)?;
                }
                down.parts.push(Part {
                    project: project.id,
                    state: *state,
                    read: VecDeque::new(),
                    below: Some(list.after.unwrap_or((i64::MAX, i64::MAX))),
                });
                down.add_next(down.parts.len() - 1)?;
            }
        }
        Ok(down)
    }

    /// Adds those that are above `after` now, and were below it.
    fn add_moved(
        &mut self,
        project: i64,
        state: State,
        after: Place,
    ) -> Result<(), storage::Error> {
        let (main, opened) = (self.list.main, self.list.opened);
        let mut query = main.prepare_cached(&self.list.sql(Read::Moved))?;
        let key = self.list.key(project, state, after, opened);
        let mut rows = query.query(params_from_iter(key))?;
        while let Some(row) = rows.next()? {
            let place = self
                .list
                .place((row.get(0)?, row.get(1)?), row.get(2)?)?
                .filter(|place| self.list.is_next(*place));
            self.next.extend(place.map(|place| Candidate {
                place,
                from: Source::Before,
            }));
        }
        Ok(())
    }

    /// Adds the next Issue of the part with this number, if it has any more.
    fn add_next(&mut self, number: usize) -> Result<(), storage::Error> {
        let part = &mut self.parts[number];
        if let (true, Some(below)) = (part.read.is_empty(), part.below) {
            let most = READ_TOGETHER as i64;
            let mut query = self.list.main.prepare_cached(&self.list.sql(Read::Below))?;
            let key = self.list.key(part.project, part.state, below, most);
            let rows = query.query_map(params_from_iter(key), |row| {
                Ok(((row.get(0)?, row.get(1)?), row.get(2)?))
            })?;
            part.read = rows.collect::<Result<_, _>>()?;
            let is_end = part.read.len() < READ_TOGETHER;
            let last = part.read.back().map(|(place, _)| *place);
            part.below = last.filter(|_| !is_end);
        }
        let next = part.read.pop_front();
        self.next.extend(next.map(|(place, last_event)| Candidate {
            place,
            from: Source::Part { number, last_event },
        }));
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Place>, storage::Error> {
        while let Some(Candidate { place, from }) = self.next.pop() {
            let Source::Part { number, last_event } = from else {
                return Ok(Some(place));
            };
            self.add_next(number)?;
            if last_event <= self.list.opened {
                return Ok(Some(place));
            }
            // It goes back to where it was, which is here or further down.
            let before = self.list.place(place, last_event)?;
            self.next.extend(before.map(|place| Candidate {
                place,
                from: Source::Before,
            }));
        }
        Ok(None)
    }
}

/// What is read of a part.
#[derive(Clone, Copy, Debug)]
pub(super) enum Read {
    /// The next, below a place.
    Below,
    /// Those from a place up that got Events since. This goes through all of the pages before, but only in the index.
    Moved,
}

/// The query for it, with the values of [`List::key`]. The Issues with a Label have an index of their own, in the same
/// order. An Issue that was first seen in a time, or had an Event in it, was last seen after it began, so a list of
/// those ends there. Whoever was last seen in it had an Event in it, also if its Events are deleted by now. The
/// Issue of a Cron Monitor never had any.
pub(super) fn part(read: Read, has_label: bool, had: Option<Had>) -> String {
    let (table, id, label, first_seen_at) = match has_label {
        false => ("issues", "id", "", "first_seen_at"),
        true => (
            "issue_labels",
            "issue_id",
            "label_id = ?6 AND ",
            "(SELECT first_seen_at FROM issues WHERE id = issue_id)",
        ),
    };
    let had = match had {
        None | Some(Had::Regression) => String::new(),
        Some(Had::Start) => {
            format!("AND last_seen_at >= ?7 AND {first_seen_at} >= ?7 AND {first_seen_at} < ?8")
        }
        Some(Had::Event) => format!(
            "AND last_seen_at >= ?7 AND (last_seen_at < ?8 OR EXISTS (
                SELECT 1 FROM events WHERE events.issue_id = {table}.{id}
                    AND happened_at >= ?7 AND happened_at < ?8
            )) AND NOT EXISTS (SELECT 1 FROM cron_issues WHERE cron_issues.issue_id = {table}.{id})"
        ),
    };
    let (compared, rest) = match read {
        Read::Below => (
            "<",
            format!("ORDER BY last_seen_at DESC, {id} DESC LIMIT ?5"),
        ),
        Read::Moved => (">=", "AND last_event > ?5".to_owned()),
    };
    format!(
        "SELECT last_seen_at, {id}, last_event FROM {table}
        WHERE {label}project_id = ?1 AND state = ?2 AND (last_seen_at, {id}) {compared} (?3, ?4)
            {had} {rest}"
    )
}

/// Has the index name the Issues that a search is true of, in the order of their ids.
struct Matches<'a> {
    main: &'a Transaction<'a>,
    query: String,
    /// The last `rowid` that was read or skipped.
    after: i64,
    issues: BTreeSet<i64>,
}

impl<'a> Matches<'a> {
    fn start(list: &'a List<'a>, search: &Search) -> Self {
        let within = match list.projects {
            [project] => Within::Project(project.id),
            projects => Within::Organisation(projects[0].organisation_id),
        };
        Self {
            main: list.main,
            query: index::query(search, within),
            after: 0,
            issues: BTreeSet::new(),
        }
    }

    /// Goes on a little. Returns all of the Issues once it has them.
    fn step(&mut self) -> Result<Option<BTreeSet<i64>>, storage::Error> {
        let mut left = MATCHES_TOGETHER;
        while left > 0 {
            if self.read(&mut left)? {
                return Ok(Some(std::mem::take(&mut self.issues)));
            }
        }
        Ok(None)
    }

    /// Reads up to `left` Events, and fewer if it skips the rest of an Issue. Returns whether there are no more.
    fn read(&mut self, left: &mut i64) -> Result<bool, storage::Error> {
        let mut query = self.main.prepare_cached(
            "SELECT rowid FROM event_index WHERE event_index MATCH ?1 AND rowid > ?2
            ORDER BY rowid LIMIT ?3",
        )?;
        let mut rows = query.query((&self.query, self.after, *left))?;
        let mut of_this_issue = 0;
        while let Some(row) = rows.next()? {
            self.after = row.get(0)?;
            *left -= 1;
            let issue = index::issue_in(self.after);
            if self.issues.insert(issue) {
                of_this_issue = 0;
            }
            of_this_issue += 1;
            if of_this_issue == MATCHES_OF_ONE {
                self.after = index::last_row(issue);
                return Ok(false);
            }
        }
        Ok(*left > 0)
    }
}

pub(super) const NAMES: &str = "SELECT id, name FROM event_names
    WHERE project_id = ?1 AND kind = ?2 ORDER BY id DESC LIMIT ?3";

/// The Environments that Events of `projects` came with, the newest first.
pub fn environments(
    main: &Transaction<'_>,
    projects: &[Project],
) -> Result<Vec<String>, storage::Error> {
    let mut query = main.prepare_cached(NAMES)?;
    let mut all = Vec::<(i64, String)>::new();
    for project in projects {
        let key = (project.id, ENVIRONMENT, OFFERED as i64);
        let names = query.query_map(key, |row| Ok((row.get(0)?, row.get(1)?)))?;
        for name in names {
            all.push(name?);
        }
    }
    all.sort_unstable_by(|one, other| other.cmp(one));
    let mut names = Vec::new();
    for (_, name) in all {
        // Projects can share them.
        if names.len() < OFFERED && !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}
