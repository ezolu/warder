//! How the Events of an Issue divide over the values of each Tag, as its page shows it.

use askama::{Template, filters::HtmlSafe};

use crate::{
    events::{Breakdown, MOST_KEYS, TagCounts},
    links::Link,
    pages::{number, visit::Visit},
};

/// How many values of a Tag show at once. The others have to be opened.
const SHOWN_AT_ONCE: usize = 5;

/// How much all values may take of the page, in bytes. Each Tag gets an equal part.
const ROOM: usize = 400_000;

/// What a value takes besides its text and its link.
const AROUND: usize = 300;

/// The most bytes that one of a text can take in HTML.
const ESCAPED: usize = 5;

#[derive(Template)]
#[template(path = "issues/breakdown.html")]
pub struct Beside<'a> {
    visit: &'a Visit,
    tags: Vec<Tag>,
    /// How many Tags are counted at most, if there are so many.
    most: Option<u32>,
}

impl HtmlSafe for Beside<'_> {}

struct Tag {
    key: String,
    values: Vec<Row>,
    more: Vec<Row>,
    /// The Events with other values, and those without the Tag.
    rest: Vec<Row>,
    has_others: bool,
}

struct Row {
    /// `None` if it is empty.
    value: Option<String>,
    events: String,
    percent: i64,
    /// The Issues that have it, if they can be searched for.
    link: Option<Link>,
}

impl<'a> Beside<'a> {
    /// `find` links to the Issues that a search finds. Returns `None` if there is nothing to show.
    pub fn new(
        visit: &'a Visit,
        breakdown: &Breakdown,
        find: impl Fn(&str) -> Link,
    ) -> Option<Self> {
        let Breakdown { events, tags } = breakdown;
        let room = ROOM / tags.len().max(1);
        let shown = tags.iter().map(|it| tag(it, *events, room, &find));
        (!tags.is_empty()).then(|| Self {
            visit,
            tags: shown.collect(),
            most: (tags.len() >= MOST_KEYS as usize).then_some(MOST_KEYS),
        })
    }
}

fn tag(counts: &TagCounts, all: i64, mut room: usize, find: impl Fn(&str) -> Link) -> Tag {
    let mut values = Vec::new();
    let mut others = counts.others;
    for (place, it) in counts.values.iter().enumerate() {
        let link = it.search(&counts.key).map(|search| find(&search));
        let takes =
            AROUND + ESCAPED * it.value.len() + link.as_ref().map_or(0, |link| link.as_str().len());
        // The first one always shows. After one that does not fit, none does, as they are in order.
        if place > 0 && takes > room {
            room = 0;
            others += it.events;
            continue;
        }
        room = room.saturating_sub(takes);
        let value = Some(&it.value).filter(|value| !value.trim().is_empty());
        values.push(Row::new(value.cloned(), it.events, all, link));
    }
    let more = values.split_off(values.len().min(SHOWN_AT_ONCE));
    let rest = [
        ("Other values", others),
        ("Without it", all - counts.events()),
    ];
    let rest = rest.into_iter().filter(|(_, events)| *events > 0);
    Tag {
        key: counts.key.clone(),
        values,
        more,
        rest: rest
            .map(|(name, events)| Row::new(Some(name.to_owned()), events, all, None))
            .collect(),
        has_others: counts.others > 0,
    }
}

impl Row {
    fn new(value: Option<String>, events: i64, all: i64, link: Option<Link>) -> Self {
        // 100% is only for all of them.
        let most = if events < all { 99 } else { 100 };
        let percent = ((events * 200 + all) / (2 * all).max(1)).min(most);
        Self {
            value,
            events: match percent {
                0 => format!("{} · <1%", number(events)),
                _ => format!("{} · {percent}%", number(events)),
            },
            percent,
            link,
        }
    }

    fn shown(&self) -> &str {
        self.value.as_deref().unwrap_or("(empty)")
    }
}
