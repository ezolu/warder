//! Finds the Issues that have an Event in a trace.

use rusqlite::{OptionalExtension, Transaction};

use super::{EventId, Issue, read_issue};
use crate::{people::hex, projects::Project, storage};

/// How many Issues are shown.
pub const MOST: usize = 20;

/// The Issues with an Event in a trace, whatever Project they belong to.
#[derive(Debug, Default)]
pub struct InTrace {
    /// The newest first, at most [`MOST`], each with the id of its latest Event in the trace, in hex.
    pub issues: Vec<(Issue, String)>,
    pub has_more: bool,
}

/// Looks in `projects`, which are all of one Organisation.
pub fn find(
    main: &Transaction<'_>,
    projects: &[Project],
    trace: [u8; 16],
) -> Result<InTrace, storage::Error> {
    let mut found = InTrace::default();
    let Some(first) = projects.first() else {
        return Ok(found);
    };
    // It goes from Issue to Issue, and not through their Events, as a trace can have many of one.
    let mut next = main.prepare_cached(
        "SELECT issue_id, event_id FROM events
        WHERE organisation_id = ?1 AND trace_id = ?2 AND issue_id < ?3
        ORDER BY issue_id DESC, id DESC LIMIT 1",
    )?;
    let mut before = i64::MAX;
    loop {
        let row = next.query_row((first.organisation_id, trace, before), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, EventId>(1)?))
        });
        let Some((issue, event)) = row.optional()? else {
            return Ok(found);
        };
        before = issue;
        if found.issues.len() == MOST {
            found.has_more = true;
            return Ok(found);
        }
        let issue = read_issue(main, issue)?;
        if projects.iter().any(|it| it.id == issue.project_id) {
            found.issues.push((issue, hex(&event)));
        }
    }
}
