//! Puts the Issues that Alert rules notify about into Notifications, by reading the history of every Issue in the order
//! in which it was committed.
//!
//! What it read and what it put where commit together, so an entry is gathered once, however often the work that wrote
//! it was done and wherever Warder stopped.

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};

use super::HAS_RECIPIENT;
use crate::events::{End, Happening, State};

/// How many entries of the history are read together.
const READ_TOGETHER: usize = 1000;

/// How long a Notification gathers Issues after the first.
const GROUPED_FOR: SignedDuration = SignedDuration::from_mins(1);

/// How long a rule puts an Issue into no other Notification.
const ALERTED_ONCE_IN: SignedDuration = SignedDuration::from_mins(5);

/// How many Notifications a Channel gets in an hour before the rest wait for its end, together.
const IN_AN_HOUR: i64 = 3;

const HOUR: i64 = 60 * 60 * 1000;

/// What a rule notifies about, as a Notification says it. It is stored, so never rename one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Alerted {
    NewIssue,
    Regression,
    EndedMute,
}

impl Alerted {
    fn of(happening: Happening) -> Option<Self> {
        match happening {
            Happening::New => Some(Self::NewIssue),
            Happening::Regression => Some(Self::Regression),
            Happening::MuteEnded(End::Time | End::Volume) => Some(Self::EndedMute),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::NewIssue => "new_issue",
            Self::Regression => "regression",
            Self::EndedMute => "ended_mute",
        }
    }

    /// The column of `alert_rules` that says whether a rule notifies about it.
    fn column(self) -> &'static str {
        match self {
            Self::NewIssue => "new_issues",
            Self::Regression => "regressions",
            Self::EndedMute => "ended_mutes",
        }
    }
}

/// One entry of a history.
struct Entry {
    id: i64,
    organisation: i64,
    project: i64,
    issue: i64,
    alerted: Option<Alerted>,
    is_muted: bool,
    happened_at: i64,
    /// Whether its Project is archived or pending deletion by now, or its Organisation closed. Nothing about one is sent,
    /// also not once it is unarchived, restored or open again (ADRs 0012, 0013 and 0018).
    is_closed: bool,
}

/// Gathers what was added to the history since the last time, unless the Operator has muted all Notifications: then it is
/// passed over. Returns whether there may be more.
pub(super) fn gather(
    main: &Transaction<'_>,
    now: Timestamp,
    is_muted: bool,
) -> rusqlite::Result<bool> {
    let after: i64 = main.query_row("SELECT read_history FROM notifying", [], |row| row.get(0))?;
    let mut query = main.prepare_cached(
        "SELECT entry.id, entry.organisation_id, issues.project_id, entry.issue_id, kind, state,
            entry.happened_at,
            projects.archived_at IS NOT NULL OR projects.deleted_at IS NOT NULL
                OR organisations.closed_at IS NOT NULL
        FROM issue_history AS entry
        JOIN issues ON issues.id = entry.issue_id
        JOIN projects ON projects.id = issues.project_id
        JOIN organisations ON organisations.id = projects.organisation_id
        WHERE entry.id > ?1 ORDER BY entry.id LIMIT ?2",
    )?;
    let entries = query.query_map((after, READ_TOGETHER as i64), |row| {
        let happening = Happening::stored(4, &row.get::<_, String>(4)?)?;
        Ok(Entry {
            id: row.get(0)?,
            organisation: row.get(1)?,
            project: row.get(2)?,
            issue: row.get(3)?,
            alerted: Alerted::of(happening),
            is_muted: row.get::<_, String>(5)? == State::Muted.name(),
            happened_at: row.get(6)?,
            is_closed: row.get(7)?,
        })
    })?;
    let entries: Vec<Entry> = entries.collect::<Result<_, _>>()?;
    let Some(last) = entries.last() else {
        return Ok(false);
    };
    let sql = "UPDATE notifying SET read_history = ?1";
    main.prepare_cached(sql)?.execute([last.id])?;
    if !is_muted {
        for entry in &entries {
            // An Issue that is muted by now sends nothing.
            if let Some(alerted) = entry.alerted
                && !entry.is_muted
                && !entry.is_closed
            {
                alert(main, entry, alerted, now)?;
            }
        }
    }
    Ok(entries.len() == READ_TOGETHER)
}

/// Puts the Issue of `entry` into a Notification for each Channel of each rule that is about `alerted`, unless the rule
/// did so for something that happened less than five minutes before.
fn alert(
    main: &Transaction<'_>,
    entry: &Entry,
    alerted: Alerted,
    now: Timestamp,
) -> rusqlite::Result<()> {
    let sql = format!(
        "SELECT id FROM alert_rules
        WHERE project_id = ?1 AND is_on AND {} AND after_history < ?2 ORDER BY id",
        alerted.column()
    );
    let mut rules = main.prepare_cached(&sql)?;
    let rules = rules.query_map((entry.project, entry.id), |row| row.get(0))?;
    let rules: Vec<i64> = rules.collect::<Result<_, _>>()?;
    let mut last_alerted = main.prepare_cached(
        "SELECT alerted_at FROM alerted_issues WHERE rule_id = ?1 AND issue_id = ?2",
    )?;
    let mut alerts = main.prepare_cached(
        "INSERT INTO alerted_issues (rule_id, issue_id, organisation_id, alerted_at) VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT DO UPDATE SET alerted_at = max(alerted_at, excluded.alerted_at)",
    )?;
    let mut channels = main.prepare_cached(&format!(
        "SELECT channels.id FROM alert_rule_channels AS chosen
        JOIN channels ON channels.id = chosen.channel_id
        WHERE chosen.rule_id = ?1 AND channels.is_on AND {HAS_RECIPIENT} ORDER BY channels.id"
    ))?;
    let now_ms = now.as_millisecond();
    for rule in rules {
        let last: Option<i64> = last_alerted
            .query_row((rule, entry.issue), |row| row.get(0))
            .optional()?;
        // By when it happened, as it may be gathered later.
        let happened = entry.happened_at;
        if last.is_some_and(|last| happened < last + ALERTED_ONCE_IN.as_millis() as i64) {
            continue;
        }
        alerts.execute((rule, entry.issue, entry.organisation, happened))?;
        let chosen = channels.query_map([rule], |row| row.get(0))?;
        for channel in chosen.collect::<Result<Vec<i64>, _>>()? {
            add(main, channel, entry, alerted, now_ms)?;
        }
    }
    Ok(())
}

/// Puts the Issue of `entry` into the Notification that gathers for `channel`. If there is none, one is started that is
/// due in a minute or, after three in this hour for the Channel or its recipient, one that is due at its end.
fn add(
    main: &Transaction<'_>,
    channel: i64,
    entry: &Entry,
    alerted: Alerted,
    now: i64,
) -> rusqlite::Result<()> {
    let mut gathering = main.prepare_cached(
        "SELECT id FROM notifications WHERE channel_id = ?1 AND due_at > ?2 AND body IS NULL AND message IS NULL
        ORDER BY is_digest LIMIT 1",
    )?;
    let found: Option<i64> = gathering
        .query_row((channel, now), |row| row.get(0))
        .optional()?;
    let notification = match found {
        Some(notification) => notification,
        None => {
            let hour = now.div_euclid(HOUR) * HOUR;
            // Through a mail server that many Organisations share, the Notifications of an hour are counted for the
            // recipient across the Organisation's Projects (ADR 0023), and otherwise for the Channel.
            let sql = "SELECT CASE WHEN shared_sender
                THEN coalesce('member:' || recipient_member, 'address:' || recipient_address) END
                FROM channels WHERE id = ?1";
            let mut recipient = main.prepare_cached(sql)?;
            let recipient: Option<String> = recipient.query_row([channel], |row| row.get(0))?;
            let counted: i64 = match &recipient {
                Some(recipient) => main
                    .prepare_cached(
                        "SELECT CASE WHEN hour_at = ?3 THEN in_hour ELSE 0 END FROM recipient_hours
                        WHERE organisation_id = ?1 AND recipient = ?2",
                    )?
                    .query_row((entry.organisation, recipient, hour), |row| row.get(0))
                    .optional()?
                    .unwrap_or(0),
                None => main
                    .prepare_cached(
                        "SELECT CASE WHEN hour_at = ?2 THEN in_hour ELSE 0 END FROM channels WHERE id = ?1",
                    )?
                    .query_row((channel, hour), |row| row.get(0))?,
            };
            let (is_digest, due) = match counted < IN_AN_HOUR {
                true => (false, now + GROUPED_FOR.as_millis() as i64),
                false => (true, hour + HOUR),
            };
            if !is_digest {
                match &recipient {
                    Some(recipient) => {
                        main.prepare_cached(
                            "INSERT INTO recipient_hours (organisation_id, recipient, hour_at, in_hour)
                            VALUES (?1, ?2, ?3, ?4)
                            ON CONFLICT DO UPDATE SET hour_at = excluded.hour_at, in_hour = excluded.in_hour",
                        )?
                        .execute((entry.organisation, recipient, hour, counted + 1))?;
                    }
                    None => {
                        let sql = "UPDATE channels SET hour_at = ?2, in_hour = ?3 WHERE id = ?1";
                        main.prepare_cached(sql)?
                            .execute((channel, hour, counted + 1))?;
                    }
                }
            }
            main.prepare_cached(
                "INSERT INTO notifications (organisation_id, project_id, channel_id, is_digest, due_at)
                VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute((entry.organisation, entry.project, channel, is_digest, due))?;
            main.last_insert_rowid()
        }
    };
    main.prepare_cached(
        "INSERT OR IGNORE INTO notified_issues (notification_id, issue_id, organisation_id, happening, history_id)
        VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute((
        notification,
        entry.issue,
        entry.organisation,
        alerted.name(),
        entry.id,
    ))?;
    Ok(())
}
