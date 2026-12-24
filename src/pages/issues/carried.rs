//! What an Event carried, as its page shows it.
//!
//! Whoever has a DSN decides what is in a payload, so nothing here relies on its shape: what is not as expected
//! is shown as it is or left out, and the rest still shows. A payload of 1 MB can hold hundreds of thousands
//! of values, so each part of the page has a [`Room`], and says what did not fit. The payload has all of it.

use std::{io, slice, str};

use jiff::{Timestamp, tz::Offset};
use serde_json::Value;

use crate::events::{parse_payload, sent_message, text, time};

/// How much the stack traces of all exceptions may take of the page, and any other part, in bytes.
const ROOM_FOR_STACKS: usize = 400_000;
const ROOM: usize = 64_000;

/// What each thing that is shown takes besides its text, for the HTML around it.
const AROUND: usize = 100;

/// The longest text that is shown of a value, of a name, and of a line of source code, in bytes.
const LONGEST_VALUE: usize = 10_000;
const LONGEST_NAME: usize = 300;
const LONGEST_LINE: usize = 500;

/// The longest value with others in it that stays on one line.
const ONE_LINE: usize = 80;

const MOST_EXCEPTIONS: usize = 20;
const MOST_FRAMES: usize = 100;
/// Before the line that failed, and after it.
const MOST_LINES: usize = 20;

/// How many breadcrumbs show at once. Those before them have to be opened.
const LATEST_BREADCRUMBS: usize = 20;

const CUT: &str = " … (the rest is only in the payload)";

pub struct Carried {
    /// Single values, each with what it is.
    pub details: Vec<Fact>,
    pub message: Option<String>,
    pub stacks: Stacks,
    pub breadcrumbs: Breadcrumbs,
    pub request: Section,
    pub user: Section,
    pub contexts: Section,
    pub extra: Section,
}

/// The exceptions, from the one that was reported to its causes.
pub struct Stacks {
    pub exceptions: Vec<Exception>,
    pub left_out: usize,
    /// Whether there are both frames of the application's own code and others.
    pub is_mixed: bool,
}

pub struct Exception {
    /// How it belongs to the one before it.
    pub relation: Option<&'static str>,
    /// `None` for a stack trace without an exception.
    pub kind: Option<String>,
    pub value: Option<String>,
    pub is_unhandled: bool,
    /// The newest first.
    pub frames: Vec<Frame>,
    pub left_out: usize,
    /// Whether it has frames, but none of the application's own code.
    pub is_foreign: bool,
}

pub struct Frame {
    pub function: String,
    pub place: String,
    /// Whether the SDK says that it is the application's own code.
    pub is_own: bool,
    pub is_open: bool,
    pub lines: Vec<Line>,
    pub lines_left_out: usize,
    pub facts: Vec<Fact>,
    pub variables: Facts,
}

pub struct Line {
    pub number: Option<u64>,
    pub text: String,
    /// Whether it is the one that the frame was at.
    pub is_current: bool,
}

/// The oldest first.
pub struct Breadcrumbs {
    pub left_out: usize,
    pub earlier: Vec<Breadcrumb>,
    pub latest: Vec<Breadcrumb>,
}

pub struct Breadcrumb {
    /// For a program, and for a person.
    pub time: Option<(Timestamp, String)>,
    pub category: Option<String>,
    pub level: Option<String>,
    pub message: Option<String>,
    pub data: Facts,
}

pub struct Section {
    pub groups: Vec<Group>,
    pub left_out: usize,
}

pub struct Group {
    /// `None` for the values that are in no group.
    pub name: Option<String>,
    pub facts: Facts,
}

#[derive(Default)]
pub struct Facts {
    pub shown: Vec<Fact>,
    pub left_out: usize,
}

pub struct Fact {
    pub name: String,
    pub value: String,
}

impl Carried {
    /// Reads the payload of an Event that happened at `happened_at`, or returns `None` if it is not JSON.
    /// With `only_own`, the stack traces have only the frames of the application's own code.
    pub fn read(payload: &[u8], happened_at: Timestamp, only_own: bool) -> Option<Self> {
        let event = parse_payload(payload)?;
        let section = |name: &str| Room(ROOM).section(&event[name]);
        Some(Self {
            details: details(&event),
            message: sent_message(&event).map(|message| cut(message, LONGEST_VALUE)),
            stacks: stacks(&event, only_own),
            breadcrumbs: breadcrumbs(&event["breadcrumbs"], happened_at),
            request: section("request"),
            user: section("user"),
            contexts: section("contexts"),
            extra: section("extra"),
        })
    }
}

impl Frame {
    /// Whether there is more to it than where it is.
    pub fn has_more(&self) -> bool {
        !self.lines.is_empty() || !self.facts.is_empty() || !self.variables.is_empty()
    }
}

impl Breadcrumbs {
    pub fn is_empty(&self) -> bool {
        self.latest.is_empty()
    }
}

impl Breadcrumb {
    /// What its level means, if that stands out, as InkFrame calls it.
    pub fn status(&self) -> Option<&'static str> {
        match self.level.as_deref() {
            Some("fatal" | "critical" | "error") => Some("error"),
            Some("warning" | "warn") => Some("warning"),
            _ => None,
        }
    }
}

impl Section {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
}

impl Facts {
    pub fn is_empty(&self) -> bool {
        self.shown.is_empty() && self.left_out == 0
    }
}

/// How much a part of the page may still take, in bytes.
struct Room(usize);

impl Room {
    /// Takes the room for one more thing, if there is any.
    fn takes_one(&mut self) -> bool {
        let takes = self.0 >= AROUND;
        if takes {
            self.0 -= AROUND;
        }
        takes
    }

    /// Lets `fill` use up to half of what is left, so that there is some for whatever follows.
    fn half<T>(&mut self, fill: impl FnOnce(&mut Self) -> T) -> T {
        let mut half = Self(self.0 / 2);
        self.0 -= half.0;
        let filled = fill(&mut half);
        self.0 += half.0;
        filled
    }

    fn text(&mut self, text: &str, longest: usize) -> String {
        let text = cut(text.trim_end(), longest.min(self.0));
        self.0 = self.0.saturating_sub(text.len());
        text
    }

    fn value(&mut self, value: &Value) -> String {
        match value {
            // A text without anything to see is shown in quotes.
            Value::String(text) if !is_empty(value) => self.text(text, LONGEST_VALUE),
            Value::Array(_) | Value::Object(_) => {
                let text = json(value, LONGEST_VALUE.min(self.0));
                self.0 = self.0.saturating_sub(text.len());
                text
            }
            _ => self.text(&value.to_string(), LONGEST_VALUE),
        }
    }

    /// The same, unless `value` is empty.
    fn value_if_any(&mut self, value: &Value) -> Option<String> {
        (!is_empty(value)).then(|| self.value(value))
    }

    fn facts<'a>(&mut self, pairs: impl IntoIterator<Item = (&'a str, &'a Value)>) -> Facts {
        let mut facts = Facts::default();
        for (name, value) in pairs {
            if self.takes_one() {
                let name = self.text(name, LONGEST_NAME);
                let value = self.value(value);
                facts.shown.push(Fact { name, value });
            } else {
                facts.left_out += 1;
            }
        }
        facts
    }

    /// The values in `value`, and a group for each that has names for what is in it.
    fn section(mut self, value: &Value) -> Section {
        let mut section = Section {
            groups: Vec::new(),
            left_out: 0,
        };
        if is_empty(value) {
            return section;
        }
        let all = pairs(value).unwrap_or_else(|| vec![("value", value)]);
        let (groups, single): (Vec<_>, Vec<_>) = filled(all)
            .map(|(name, value)| (name, value, pairs(value)))
            .partition(|(_, _, pairs)| pairs.is_some());
        let single = single.into_iter().map(|(name, value, _)| (name, value));
        let facts = self.half(|room| room.facts(single));
        if !facts.is_empty() {
            section.groups.push(Group { name: None, facts });
        }
        for (name, _, pairs) in groups {
            if !self.takes_one() {
                section.left_out += 1;
                continue;
            }
            let name = Some(self.text(name, LONGEST_NAME));
            let facts = self.half(|room| room.facts(filled(pairs.unwrap_or_default())));
            if !facts.is_empty() {
                section.groups.push(Group { name, facts });
            }
        }
        section
    }
}

/// `text`, with at most `longest` bytes of it.
fn cut(text: &str, longest: usize) -> String {
    if text.len() <= longest {
        return text.to_owned();
    }
    let shown = &text[..text.floor_char_boundary(longest)];
    format!("{shown}{CUT}")
}

/// `value` as JSON, with at most `longest` bytes of it. Nothing beyond that is written, because indented JSON
/// can be a hundred times as long as what was sent.
fn json(value: &Value, longest: usize) -> String {
    let mut line = Limited::new(ONE_LINE.min(longest));
    if serde_json::to_writer(&mut line, value).is_ok() {
        return line.into_text();
    }
    let mut lines = Limited::new(longest);
    let is_whole = serde_json::to_writer_pretty(&mut lines, value).is_ok();
    let text = lines.into_text();
    if is_whole { text } else { text + CUT }
}

/// Takes what is written up to a limit, and then fails.
struct Limited {
    written: Vec<u8>,
    limit: usize,
}

impl Limited {
    fn new(limit: usize) -> Self {
        let written = Vec::new();
        Self { written, limit }
    }

    /// Without the half of a character at its end.
    fn into_text(self) -> String {
        let valid = self.written.utf8_chunks().next();
        valid.map_or_else(String::new, |chunk| chunk.valid().to_owned())
    }
}

impl io::Write for Limited {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let fits = bytes.len().min(self.limit - self.written.len());
        self.written.extend_from_slice(&bytes[..fits]);
        // Fewer than there are make `write_all` ask again, and nothing at all makes it fail.
        Ok(fits)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Whether there is nothing in `value` to show.
fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(values) => values.is_empty(),
        Value::Object(values) => values.values().all(Value::is_null),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// Those of `pairs` that have something to show.
fn filled<'a>(pairs: Vec<(&'a str, &'a Value)>) -> impl Iterator<Item = (&'a str, &'a Value)> {
    pairs.into_iter().filter(|(_, value)| !is_empty(value))
}

/// Names with their values, which SDKs send as an object or as a list of pairs. `None` if `value` is neither.
fn pairs(value: &Value) -> Option<Vec<(&str, &Value)>> {
    match value {
        Value::Object(values) => {
            let values = values.iter();
            Some(values.map(|(name, value)| (name.as_str(), value)).collect())
        }
        Value::Array(values) if !values.is_empty() => {
            let pair = |value: &'_ Value| value.as_array().is_some_and(|pair| pair.len() == 2);
            let values = values.iter().filter(|value| !value.is_null());
            let values = values.map(|it| pair(it).then_some((it[0].as_str()?, &it[1])));
            values.collect()
        }
        _ => None,
    }
}

/// The things in `value`, which SDKs send as `{"values": […]}`, as a list, or alone.
fn list(value: &Value) -> &[Value] {
    match value {
        Value::Array(values) => values,
        Value::Object(all) => match all.get("values") {
            Some(values) => list(values),
            None => slice::from_ref(value),
        },
        _ => &[],
    }
}

fn details(event: &Value) -> Vec<Fact> {
    let mut details = Vec::new();
    for (name, key) in [
        ("Level", "level"),
        ("Transaction", "transaction"),
        ("Logger", "logger"),
        ("Platform", "platform"),
    ] {
        details.extend(fact(name, text(&event[key])));
    }
    let sdk = ["name", "version"].map(|part| text(&event["sdk"][part]));
    let sdk: Vec<_> = sdk.into_iter().flatten().collect();
    let sdk = (!sdk.is_empty()).then(|| sdk.join(" "));
    details.extend(fact("SDK", sdk.as_deref()));
    details
}

fn fact(name: &str, value: Option<&str>) -> Option<Fact> {
    Some(Fact {
        name: name.to_owned(),
        value: cut(value?.trim_end(), LONGEST_NAME),
    })
}

fn stacks(event: &Value, only_own: bool) -> Stacks {
    let sent = list(&event["exception"]).iter().rev();
    let sent: Vec<_> = sent.filter(|it| !is_empty(it)).collect();
    let of_exceptions: Vec<_> = sent.iter().map(|it| frames(it)).collect();
    let mut all: Vec<(&Value, &[Value])> = sent.iter().copied().zip(of_exceptions).collect();
    if all.iter().all(|(_, frames)| frames.is_empty()) {
        // Where the Event was sent from. Without an exception, it stands alone.
        let frames = frames_beside(event);
        match all.first_mut() {
            Some(reported) => reported.1 = frames,
            None if !frames.is_empty() => all.push((&Value::Null, frames)),
            None => {}
        }
    }
    let left_out = all.len().saturating_sub(MOST_EXCEPTIONS);
    all.truncate(MOST_EXCEPTIONS);
    let has = |own: bool| {
        let mut frames = all.iter().flat_map(|(_, frames)| *frames);
        frames.any(|frame| !is_empty(frame) && is_own(frame) == own)
    };
    let is_mixed = has(true) && has(false);
    let room = ROOM_FOR_STACKS / all.len().max(1);
    let exceptions = all.iter().enumerate();
    let mut exceptions: Vec<_> = exceptions
        .map(|(position, (sent, frames))| {
            let mut exception = exception(sent, frames, only_own, &mut Room(room));
            exception.relation = (position > 0).then(|| relation(sent));
            exception
        })
        .collect();
    open_one(&mut exceptions);
    Stacks {
        exceptions,
        left_out,
        is_mixed,
    }
}

/// Opens the newest frame of the application's own code, or else the newest, that has something to show.
fn open_one(exceptions: &mut [Exception]) {
    for only_own in [true, false] {
        let mut frames = exceptions.iter_mut().flat_map(|it| &mut it.frames);
        let newest = frames.find(|it| it.has_more() && (it.is_own || !only_own));
        if let Some(frame) = newest {
            frame.is_open = true;
            return;
        }
    }
}

fn frames(of: &Value) -> &[Value] {
    let frames = of["stacktrace"]["frames"].as_array();
    frames.map(Vec::as_slice).unwrap_or_default()
}

/// The frames that are not of an exception: those of the Event, or of the thread that sent it.
fn frames_beside(event: &Value) -> &[Value] {
    let threads = list(&event["threads"]);
    let is_meant = |it: &&Value| it["crashed"] == true || it["current"] == true;
    let mut meant = threads.iter().filter(is_meant).chain(threads).map(frames);
    match frames(event) {
        [] => meant.find(|it| !it.is_empty()).unwrap_or_default(),
        frames => frames,
    }
}

/// How an exception belongs to the one that is shown before it.
fn relation(exception: &Value) -> &'static str {
    match text(&exception["mechanism"]["source"]) {
        // Such as `exceptions[0]`.
        Some(source) if source.ends_with(']') => "One of a group",
        Some("__context__") => "Raised while handling",
        _ => "Caused by",
    }
}

fn is_own(frame: &Value) -> bool {
    frame["in_app"] == true
}

fn exception(sent: &Value, frames: &[Value], only_own: bool, room: &mut Room) -> Exception {
    let frames = frames.iter().rev().filter(|it| !is_empty(it));
    let all = frames.clone().count();
    let chosen = frames.filter(|it| !only_own || is_own(it));
    let count = chosen.clone().count();
    let kind = room
        .value_if_any(&sent["type"])
        .or_else(|| (!sent.is_null()).then(|| "Exception".to_owned()));
    // One that is only a text is its own value.
    let value = if sent.is_string() {
        sent
    } else {
        &sent["value"]
    };
    Exception {
        relation: None,
        kind,
        value: room.value_if_any(value),
        is_unhandled: sent["mechanism"]["handled"] == false,
        frames: chosen
            .take(MOST_FRAMES)
            .map(|it| room.half(|room| frame(it, room)))
            .collect(),
        left_out: count.saturating_sub(MOST_FRAMES),
        is_foreign: only_own && count == 0 && all > 0,
    }
}

fn frame(sent: &Value, room: &mut Room) -> Frame {
    let part = |name| text(&sent[name]);
    let function = part("function").or_else(|| text(sent));
    let names = [
        "filename",
        "abs_path",
        "module",
        "package",
        "instruction_addr",
    ];
    let file = names.into_iter().find_map(part).unwrap_or("");
    let mut place = room.text(file, LONGEST_NAME);
    let line = number(&sent["lineno"]);
    for number in [line, line.and(number(&sent["colno"]))].iter().flatten() {
        place += &format!(":{number}");
    }
    let (lines, lines_left_out) = lines(sent, line, room);
    let mut facts = Vec::new();
    for (name, key) in [("Path", "abs_path"), ("Module", "module")] {
        facts.extend(fact(name, part(key).filter(|it| *it != file)));
    }
    Frame {
        function: room.text(function.unwrap_or("Unknown function"), LONGEST_NAME),
        place,
        is_own: is_own(sent),
        is_open: false,
        lines,
        lines_left_out,
        facts,
        // Whether one is empty can be what matters.
        variables: room.facts(pairs(&sent["vars"]).unwrap_or_default()),
    }
}

/// A number of a line or column, which is at least 1.
fn number(value: &Value) -> Option<u64> {
    let number = value.as_u64().or_else(|| value.as_str()?.parse().ok());
    number.filter(|number| *number > 0)
}

/// The source code around the line `current`, and how many lines of it are left out.
fn lines(frame: &Value, current: Option<u64>, room: &mut Room) -> (Vec<Line>, usize) {
    let around = |name| frame[name].as_array().map_or(&[][..], Vec::as_slice);
    let (before, after) = (around("pre_context"), around("post_context"));
    let here = Some(&frame["context_line"]).filter(|it| it.is_string());
    let sent = before.len() + after.len() + usize::from(here.is_some());
    let before = &before[before.len().saturating_sub(MOST_LINES)..];
    let after = &after[..after.len().min(MOST_LINES)];

    let at = before.len() as u64;
    let all = (0..).zip(before).chain(here.map(|it| (at, it)));
    let mut lines = Vec::new();
    for (position, line) in all.chain((at + 1..).zip(after)) {
        if !room.takes_one() {
            break;
        }
        let number = current.and_then(|it| it.checked_add(position)?.checked_sub(at));
        lines.push(Line {
            number: number.filter(|number| *number > 0),
            text: room.text(line.as_str().unwrap_or(""), LONGEST_LINE),
            is_current: position == at,
        });
    }
    let left_out = sent - lines.len();
    (lines, left_out)
}

fn breadcrumbs(sent: &Value, happened_at: Timestamp) -> Breadcrumbs {
    let mut room = Room(ROOM);
    let mut left_out = 0;
    let mut latest = Vec::new();
    // Those right before the Event matter most, so they get the room first.
    for sent in list(sent).iter().rev().filter(|it| !is_empty(it)) {
        if room.takes_one() {
            latest.push(room.half(|room| breadcrumb(sent, happened_at, room)));
        } else {
            left_out += 1;
        }
    }
    let mut earlier = latest.split_off(latest.len().min(LATEST_BREADCRUMBS));
    latest.reverse();
    earlier.reverse();
    Breadcrumbs {
        left_out,
        earlier,
        latest,
    }
}

fn breadcrumb(sent: &Value, happened_at: Timestamp, room: &mut Room) -> Breadcrumb {
    let day = |time: Timestamp| Offset::UTC.to_datetime(time).date();
    let time = time(&sent["timestamp"]).map(|time| {
        let format = match day(time) == day(happened_at) {
            true => "%H:%M:%S%.3f",
            false => "%-d %b %H:%M:%S%.3f",
        };
        (time, time.strftime(format).to_string())
    });
    let kind = text(&sent["category"]).or_else(|| text(&sent["type"]));
    let message = if sent.is_string() {
        sent
    } else {
        &sent["message"]
    };
    let data = &sent["data"];
    Breadcrumb {
        time,
        category: kind.map(|it| room.text(it, LONGEST_NAME)),
        level: text(&sent["level"]).map(|it| room.text(it, LONGEST_NAME)),
        message: room.value_if_any(message),
        data: room.facts(filled(pairs(data).unwrap_or_else(|| vec![("data", data)]))),
    }
}
