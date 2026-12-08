//! The Releases of each Project, in the one order that everything uses (ADR 0006).
//!
//! The order is in the database, where an index has it: by epoch, then by the precedence of a SemVer, then by which
//! was seen first. The last epoch is always that of the highest Release, so a new one only has to be compared with
//! that.

use rusqlite::{OptionalExtension, Transaction};

use crate::{projects::Project, storage};

/// How many a person can choose from.
pub const OFFERED: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub id: i64,
    /// Exactly as the SDK sends it.
    pub name: String,
}

/// A Release that an Event came from.
pub struct Seen {
    pub release: Release,
    /// Whether it was never seen before, and is higher than all that were.
    pub is_next: bool,
}

/// Finds the Release called `name`, or gives it its place if it is new. That place never changes.
pub fn see(
    main: &Transaction<'_>,
    (organisation, project): (i64, i64),
    name: &str,
) -> rusqlite::Result<Seen> {
    let mut find =
        main.prepare_cached("SELECT id FROM releases WHERE project_id = ?1 AND name = ?2")?;
    let known = find.query_row((project, name), |row| row.get(0));
    let seen = |id, is_next| Seen {
        release: Release {
            id,
            name: name.to_owned(),
        },
        is_next,
    };
    if let Some(id) = known.optional()? {
        return Ok(seen(id, false));
    }
    let precedence = precedence(name);
    let highest: Option<(i64, Vec<u8>)> = main
        .prepare_cached(
            "SELECT epoch, precedence FROM releases WHERE project_id = ?1
            ORDER BY epoch DESC, precedence DESC, id DESC LIMIT 1",
        )?
        .query_row([project], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (epoch, is_next) = match highest {
        None => (0, true),
        Some((epoch, highest)) if highest.is_empty() != precedence.is_empty() => (epoch + 1, true),
        Some((epoch, highest)) => (epoch, precedence >= highest),
    };
    main.prepare_cached(
        "INSERT INTO releases (organisation_id, project_id, name, epoch, precedence)
        VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute((organisation, project, name, epoch, precedence))?;
    Ok(seen(main.last_insert_rowid(), is_next))
}

/// The one with the id `id`, if it is of `project`.
pub fn find(main: &Transaction<'_>, project: i64, id: i64) -> rusqlite::Result<Option<Release>> {
    let sql = "SELECT id, name FROM releases WHERE project_id = ?1 AND id = ?2";
    let mut query = main.prepare_cached(sql)?;
    let found = query.query_row((project, id), |row| {
        Ok(Release {
            id: row.get(0)?,
            name: row.get(1)?,
        })
    });
    found.optional()
}

/// Whether `release` is `other` or comes after it. Both are ids of the same Project.
pub fn is_at_or_after(main: &Transaction<'_>, release: i64, other: i64) -> rusqlite::Result<bool> {
    let mut query = main.prepare_cached(
        "SELECT (this.epoch, this.precedence, this.id) >= (other.epoch, other.precedence, other.id)
        FROM releases AS this, releases AS other WHERE this.id = ?1 AND other.id = ?2",
    )?;
    query.query_row((release, other), |row| row.get(0))
}

pub(super) const HIGHEST: &str = "SELECT id, name FROM releases WHERE project_id = ?1
    ORDER BY epoch DESC, precedence DESC, id DESC LIMIT ?2";

/// The highest ones that `project` has, from the top.
pub fn highest(
    main: &Transaction<'_>,
    project: i64,
    most: usize,
) -> rusqlite::Result<Vec<Release>> {
    let mut query = main.prepare_cached(HIGHEST)?;
    let releases = query.query_map((project, most as i64), |row| {
        Ok(Release {
            id: row.get(0)?,
            name: row.get(1)?,
        })
    })?;
    releases.collect()
}

/// The names that a filter for `projects` offers: the highest Release of each, then the second of each, and so on.
pub fn names(main: &Transaction<'_>, projects: &[Project]) -> Result<Vec<String>, storage::Error> {
    let mut all = Vec::new();
    for project in projects {
        let releases = highest(main, project.id, OFFERED)?;
        all.extend(releases.into_iter().enumerate());
    }
    all.sort_by_key(|(place, _)| *place);
    let mut names = Vec::new();
    for (_, release) in all {
        // Projects can share them.
        if names.len() < OFFERED && !names.contains(&release.name) {
            names.push(release.name);
        }
    }
    Ok(names)
}

/// What the bytes of a version start with after its three numbers.
const PRE_RELEASE: u8 = 1;
const NO_PRE_RELEASE: u8 = 2;

/// What the parts of a pre-release start with. Fewer parts come first, and so do numbers.
const END: u8 = 0;
const NUMBER: u8 = 1;
const WORD: u8 = 2;

/// Bytes that compare as SemVer orders its versions, or none if `name` is not exactly one. They are in people's
/// databases, so they must stay the same.
pub fn precedence(name: &str) -> Vec<u8> {
    parse(name).unwrap_or_default()
}

fn parse(name: &str) -> Option<Vec<u8>> {
    let (version, build) = match name.split_once('+') {
        Some((version, build)) => (version, Some(build)),
        None => (name, None),
    };
    // It has to be valid, but does not count.
    if !build.is_none_or(|build| build.split('.').all(is_identifier)) {
        return None;
    }
    let (numbers, pre_release) = match version.split_once('-') {
        Some((numbers, pre_release)) => (numbers, Some(pre_release)),
        None => (version, None),
    };
    let mut bytes = Vec::new();
    let mut numbers = numbers.split('.');
    for _ in 0..3 {
        add_number(&mut bytes, numbers.next()?)?;
    }
    if numbers.next().is_some() {
        return None;
    }
    let Some(pre_release) = pre_release else {
        bytes.push(NO_PRE_RELEASE);
        return Some(bytes);
    };
    bytes.push(PRE_RELEASE);
    for part in pre_release.split('.') {
        if is_number(part) {
            bytes.push(NUMBER);
            add_number(&mut bytes, part)?;
        } else if is_identifier(part) {
            bytes.push(WORD);
            bytes.extend(part.as_bytes());
            bytes.push(END);
        } else {
            return None;
        }
    }
    bytes.push(END);
    Some(bytes)
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_identifier(text: &str) -> bool {
    let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    !text.is_empty() && text.bytes().all(is_allowed)
}

/// Adds how many digits it has, and then those, as SemVer has no largest number.
fn add_number(bytes: &mut Vec<u8>, digits: &str) -> Option<()> {
    if !is_number(digits) || (digits.len() > 1 && digits.starts_with('0')) {
        return None;
    }
    bytes.extend(u16::try_from(digits.len()).ok()?.to_be_bytes());
    bytes.extend(digits.as_bytes());
    Some(())
}
