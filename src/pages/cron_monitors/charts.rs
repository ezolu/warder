//! The runs of a Cron Monitor as charts: on a timeline of the last 24 hours, and by how long they took.
//!
//! Both are drawn here, as pages have no script and no inline style. What goes across is in percent and what goes up is in
//! pixels, so a chart fits any width and its shapes keep theirs. Each kind of run has a shape of its own, and so needs no
//! colour. Whatever a chart shows is on the page as text too.

use jiff::{SignedDuration, Timestamp};

use super::{duration, number};
use crate::cron_monitors::{
    Counts, CronMonitor, Environment, Outcome, Run, SLOT, SLOTS, State as RunState, Timeline,
};

/// How a run is drawn. `templates/cron_monitors/marks.html` has the shapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Succeeded,
    Failed,
    Missed,
    TooLong,
    InProgress,
    NoResult,
}

/// Each with its name, for the legend.
pub const KINDS: [(Kind, &str); 6] = [
    (Kind::Succeeded, "Succeeded"),
    (Kind::Failed, "Failed"),
    (Kind::Missed, "Missed"),
    (Kind::TooLong, "Took too long"),
    (Kind::InProgress, "In progress"),
    (Kind::NoResult, "No result"),
];

impl Kind {
    /// What the style sheet calls it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed | Self::Missed | Self::TooLong => "failure",
            Self::InProgress | Self::NoResult => "in-progress",
        }
    }

    fn of(state: RunState) -> Self {
        match state {
            RunState::InProgress => Self::InProgress,
            RunState::NoResult => Self::NoResult,
            RunState::Missed => Self::Missed,
            RunState::TooLong => Self::TooLong,
            RunState::Ended(Outcome::Succeeded) => Self::Succeeded,
            RunState::Ended(Outcome::Failed) => Self::Failed,
        }
    }
}

/// A shape in a chart. Its places and its width are in percent of the chart's.
pub struct Mark {
    pub kind: Kind,
    pub left: String,
    pub middle: String,
    pub width: String,
    /// `L` if a run was late, and `E` if one was extra.
    pub letters: &'static str,
    /// What a pointer is told that rests on it.
    pub title: String,
}

impl Mark {
    /// The one in the places from `first` on, of `places` in the chart. It takes up `count` of them.
    fn new(kind: Kind, (first, count, places): (usize, usize, usize), title: String) -> Self {
        let place = 100.0 / places as f64;
        let (left, width) = (first as f64 * place, count as f64 * place);
        // So that there is a gap to the next.
        let gap = place / 10.0;
        Self {
            kind,
            left: percent(left + gap),
            middle: percent(left + width / 2.0),
            width: percent(width - 2.0 * gap),
            letters: "",
            title,
        }
    }
}

fn percent(value: f64) -> String {
    format!("{value:.2}")
}

fn letters(is_late: bool, is_extra: bool) -> &'static str {
    match (is_late, is_extra) {
        (true, true) => "LE",
        (true, false) => "L",
        (false, true) => "E",
        (false, false) => "",
    }
}

fn time_of_day(time: Timestamp) -> String {
    time.strftime("%H:%M").to_string()
}

/// The times below a timeline that ends at `now`, each with its place in percent and which end of it is there.
pub fn times(now: Timestamp) -> [(u32, &'static str, String); 5] {
    let start = Timeline::start(now);
    let at = |quarter: i32| time_of_day(start + SLOT * (SLOTS as i32 / 4 * quarter));
    [
        (0, "start", at(0)),
        (25, "middle", at(1)),
        (50, "middle", at(2)),
        (75, "middle", at(3)),
        (100, "end", "Now".to_owned()),
    ]
}

impl Counts {
    /// The one that shows where there are several: a failure before anything else.
    fn kind(&self) -> Option<Kind> {
        let by_weight = [
            (self.failed, Kind::Failed),
            (self.too_long, Kind::TooLong),
            (self.missed, Kind::Missed),
            (self.no_result, Kind::NoResult),
            (self.in_progress, Kind::InProgress),
            (self.succeeded, Kind::Succeeded),
        ];
        let found = by_weight.into_iter().find(|(count, _)| *count > 0);
        found.map(|(_, kind)| kind)
    }

    fn letters(&self) -> &'static str {
        letters(self.late > 0, self.extra > 0)
    }

    /// Whether all it has succeeded on time.
    fn is_ordinary(&self) -> bool {
        self.succeeded == self.all() && self.late == 0 && self.extra == 0
    }

    pub fn described(&self) -> String {
        let join = |counts: &[(i64, &str)]| {
            let counts = counts.iter().filter(|(count, _)| *count > 0);
            let counts = counts.map(|(count, name)| format!("{} {name}", number(*count)));
            counts.collect::<Vec<_>>().join(", ")
        };
        let states = join(&[
            (self.failed, "failed"),
            (self.missed, "missed"),
            (self.too_long, "took too long"),
            (self.no_result, "without a result"),
            (self.in_progress, "in progress"),
            (self.succeeded, "succeeded"),
        ]);
        let timings = match (self.late, self.extra) {
            (0, 0) => return states,
            (0, extra) => format!("{} of them extra", number(extra)),
            (late, 0) => format!("{} of them late", number(late)),
            (late, extra) => format!("{} of them late, {} extra", number(late), number(extra)),
        };
        format!("{states}; {timings}")
    }
}

/// How many half hours are described one by one. Nobody wants to hear more of them, and the counts have them all.
const DESCRIBED: usize = 10;

/// The timeline of one Environment, in words and as shapes.
pub struct Lane {
    pub counts: Counts,
    pub marks: Vec<Mark>,
    /// The last half hours in which not everything succeeded on time.
    pub described: String,
}

impl Lane {
    pub fn new(monitor: &CronMonitor, environment: &Environment, timeline: &Timeline) -> Self {
        let mut marks: Vec<Mark> = Vec::new();
        let mut others = Vec::new();
        let mut has_ordinary = false;
        let mut slot = 0;
        while slot < SLOTS {
            let counts = timeline.slots[slot];
            let Some(kind) = counts.kind() else {
                slot += 1;
                continue;
            };
            // Half hours after each other that are as they should be are one shape.
            let following = timeline.slots[slot..].iter();
            let ordinary = following.take_while(|it| it.kind().is_some() && it.is_ordinary());
            let count = ordinary.count().max(1);
            let all = timeline.slots[slot..slot + count].iter();
            let all: i64 = all.map(Counts::all).sum();
            let what = match counts.is_ordinary() {
                true => format!("{} succeeded", number(all)),
                false => counts.described(),
            };
            let at = |slot: usize| time_of_day(timeline.start + SLOT * slot as i32);
            let earlier = match timeline.earlier {
                earlier if earlier > 0 && slot == 0 => {
                    format!(", with {} that started earlier", number(earlier))
                }
                _ => String::new(),
            };
            let title = format!("{} to {} UTC{earlier}: {what}", at(slot), at(slot + count));
            match counts.is_ordinary() {
                true => has_ordinary = true,
                false => others.push(format!(" {title}.")),
            }
            let mut mark = Mark::new(kind, (slot, count, SLOTS), title);
            mark.letters = counts.letters();
            marks.push(mark);
            slot += count;
        }
        let left_out = others.len().saturating_sub(DESCRIBED);
        let mut described = format!(
            "Runs of {} in {} in the last 24 hours.",
            monitor.name, environment.name
        );
        if left_out > 0 {
            described += &format!(
                " The last {DESCRIBED} half hours with anything out of the ordinary, of {}:",
                others.len()
            );
        }
        described += &others[left_out..].concat();
        described += match (has_ordinary, others.is_empty()) {
            (false, _) => "",
            (true, true) => " All succeeded on time.",
            (true, false) => " All others succeeded on time.",
        };
        Self {
            counts: timeline.counts(),
            marks,
            described,
        }
    }
}

/// How many runs the chart of durations has.
const CHARTED: usize = 30;

/// How high it is, in pixels, without the shapes below it and the room above the highest bar.
const HEIGHT: f64 = 160.0;
const ABOVE: f64 = 12.0;
/// So that a short run can be seen beside a long one.
const LOWEST: f64 = 2.0;

/// How far apart two names at the side have to be.
const NAME_HEIGHT: f64 = 34.0;

/// How long the last runs took, against the limit.
pub struct Durations {
    /// From the first, each with the top of its bar if it has one.
    pub bars: Vec<(Mark, Option<String>)>,
    /// The lines across: what each is, how long that is, and where.
    pub lines: Vec<(&'static str, String, f64)>,
    pub first: Timestamp,
    pub last: Timestamp,
    /// What the chart says, in sentences.
    pub said: Vec<String>,
}

impl Durations {
    /// `None` if there are no runs. The last of `runs` comes first.
    pub fn new(monitor: &CronMonitor, runs: &[Run], now: Timestamp) -> Option<Self> {
        let runs = &runs[..runs.len().min(CHARTED)];
        let (newest, oldest) = (runs.first()?, runs.last()?);
        let limit = SignedDuration::from_mins(monitor.may_take.into()).as_millis() as i64;
        let longest = runs.iter().filter_map(|run| run.lasted(now)).max();
        let scale = Scale::new(limit, longest.unwrap_or_default());
        let bars = runs.iter().rev().enumerate().map(|(place, run)| {
            let started = time_and_day(run.started_at);
            let timing = match (run.is_late, run.due_at) {
                (true, _) => ", late",
                (false, None) => ", extra",
                _ => "",
            };
            let took = match run.lasted(now) {
                Some(_) => format!(", {}", run.took(&now)),
                None => String::new(),
            };
            let title = format!("{started}: {}{timing}{took}", run.result());
            let mut mark = Mark::new(Kind::of(run.state), (place, 1, CHARTED), title);
            mark.letters = letters(run.is_late, run.due_at.is_none());
            let top = run.lasted(now).map(|lasted| {
                let top = scale.place(lasted).min(ABOVE + HEIGHT - LOWEST);
                format!("{top:.1}")
            });
            (mark, top)
        });
        let mut lines = Vec::new();
        if scale.has_limit {
            lines.push(("Limit", duration(limit), scale.place(limit)));
        }
        if let Some(longest) = longest.filter(|longest| *longest > 0 && *longest <= scale.top) {
            let place = scale.place(longest);
            if lines
                .iter()
                .all(|(_, _, it)| (it - place).abs() >= NAME_HEIGHT)
            {
                lines.push(("Longest", duration(longest), place));
            }
        }
        Some(Self {
            bars: bars.collect(),
            lines,
            first: oldest.started_at,
            last: newest.started_at,
            said: said(runs, &scale, limit, longest),
        })
    }

    pub fn title(&self) -> String {
        match self.bars.len() {
            1 => "How long the last run took".to_owned(),
            count => format!("How long the last {count} runs took"),
        }
    }
}

fn time_and_day(time: Timestamp) -> String {
    time.strftime("%-d %b, %H:%M UTC").to_string()
}

impl Run {
    /// For how many milliseconds it ran, or has run so far. `None` if nobody can tell.
    fn lasted(&self, now: Timestamp) -> Option<i64> {
        match self.state {
            RunState::Missed | RunState::NoResult => None,
            RunState::InProgress | RunState::TooLong if !self.has_ended => {
                Some((now.as_millisecond() - self.started_at.as_millisecond()).max(0))
            }
            _ => self.took,
        }
    }
}

/// How many milliseconds the chart goes up to, so that one can see both the limit and whether the job gets slower.
struct Scale {
    top: i64,
    /// Whether the limit is in it.
    has_limit: bool,
}

impl Scale {
    fn new(limit: i64, longest: i64) -> Self {
        // Beside a limit that is far above, all bars would look the same.
        let has_limit = longest == 0 || longest >= limit / 5;
        let top = match has_limit {
            // And beside one run that hung for a day, all others would.
            true => longest.max(limit).min(limit * 3),
            false => longest,
        };
        Self { top, has_limit }
    }

    /// How far from the top of the chart the end of a bar is. One that is too long for the chart ends above all others.
    fn place(&self, lasted: i64) -> f64 {
        match lasted > self.top {
            true => 0.0,
            false => ABOVE + HEIGHT * (1.0 - lasted as f64 / self.top.max(1) as f64),
        }
    }
}

/// How many runs are compared with those before them, and how many of each are needed for that.
const COMPARED: usize = 10;
const ENOUGH: usize = 5;

fn said(runs: &[Run], scale: &Scale, limit: i64, longest: Option<i64>) -> Vec<String> {
    let limit = duration(limit);
    let mut said = Vec::new();
    match longest {
        None => said.push(format!(
            "The limit is {limit}. None of these runs has reported how long it took."
        )),
        Some(longest) => {
            let longest = duration(longest);
            said.push(match scale.has_limit {
                true => format!("The limit is {limit}, and the longest took {longest}."),
                false => format!(
                    "The limit is {limit}, far above this chart. The longest took {longest}."
                ),
            });
        }
    }
    if longest.is_some_and(|longest| longest > scale.top) {
        let top = duration(scale.top);
        said.push(format!("Bars that reach the top took longer than {top}."));
    }
    // Only those that did their work say how long that takes.
    let typical = |runs: &[Run]| {
        let did_work = |run: &&Run| run.has_ended && run.state != RunState::Ended(Outcome::Failed);
        let took = runs.iter().filter(did_work).filter_map(|run| run.took);
        let mut took: Vec<i64> = took.collect();
        took.sort_unstable();
        (took.len() >= ENOUGH).then(|| took[took.len() / 2])
    };
    let (last, before) = runs.split_at(runs.len().min(COMPARED));
    if let (Some(last), Some(before)) = (typical(last), typical(before)) {
        said.push(format!(
            "The last {COMPARED} typically took {}, and those before them {}.",
            duration(last),
            duration(before)
        ));
    }
    said
}
