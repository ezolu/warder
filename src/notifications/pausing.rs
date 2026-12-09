//! What becomes of a Channel after each attempt (ADR 0024). A temporary failure pauses the whole Channel, from 2 seconds
//! doubling up to an hour, and never for less than the receiver asks; then one Notification tests it, and a success ends
//! the pause. A permanent error stops it at once, and so do 24 hours of failures without a success. A stopped Channel
//! sends nothing until an Owner or Admin resumes it, and they are emailed when it stops.
//!
//! Everything here is stored with the Channel, so a restart forgets no pause.

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};

use super::{Attempt, HeldBack, Outcome, from_json, to_json};
use crate::{
    links::Links, mailer::Email, outbound::Problem, people::Organisation, storage::timestamp,
};

/// The first pause, which doubles with each failure in a row.
const FIRST_PAUSE: SignedDuration = SignedDuration::from_secs(2);
const LONGEST_PAUSE: SignedDuration = SignedDuration::from_hours(1);

/// How long failures without a success stop a Channel, and how long a Notification waits before it is dropped.
pub(super) const DAY: SignedDuration = SignedDuration::from_hours(24);

/// Each Channel may send this many quickly, and then one every [`SPACING`].
const QUICKLY: i32 = 5;
pub(super) const SPACING: SignedDuration = SignedDuration::from_secs(10);

/// Why a Channel was stopped. It is stored, so never rename one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stop {
    /// An error that would come again, such as a webhook that is gone.
    Refused(Outcome),
    /// It failed for 24 hours without a success. This is the last failure.
    FailedForADay(Outcome),
}

impl Stop {
    /// Why, for a page or an email.
    pub fn explained(self) -> String {
        match self {
            Self::Refused(outcome) => outcome.explained(),
            Self::FailedForADay(outcome) => format!(
                "Nothing reached the receiver for 24 hours. The last time: {}",
                outcome.explained()
            ),
        }
    }
}

/// What an attempt says about the Channel.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Delivered,
    /// It may work if it is tried again later.
    Temporary,
    /// It will not work until someone changes something.
    Permanent,
}

fn verdict(outcome: Outcome) -> Verdict {
    match outcome {
        Outcome::Answered(200..=299) => Verdict::Delivered,
        // Too early, too many, or not now.
        Outcome::Answered(408 | 425 | 429) => Verdict::Temporary,
        // Gone, refused, or sent elsewhere.
        Outcome::Answered(300..=499) => Verdict::Permanent,
        Outcome::Answered(_) => Verdict::Temporary,
        // Only the Operator can change these.
        Outcome::Failed(Problem::Blocked | Problem::Unencrypted | Problem::NotListed) => {
            Verdict::Permanent
        }
        Outcome::Failed(_) => Verdict::Temporary,
    }
}

/// How long to pause after `failures` in a row, with some randomness, so that Channels that failed together are not
/// tried together.
fn pause_after(failures: i64) -> SignedDuration {
    let doublings = u32::try_from(failures.clamp(1, 32) - 1).unwrap_or(0);
    let pause = FIRST_PAUSE
        .checked_mul(2_i32.saturating_pow(doublings))
        .map_or(LONGEST_PAUSE, |pause| pause.min(LONGEST_PAUSE));
    let mut random = [0; 2];
    getrandom::fill(&mut random).expect("the system has random bytes");
    // Up to a quarter more.
    let more = pause.as_millis() as i64 * i64::from(u16::from_le_bytes(random)) / 4 / 65_536;
    pause + SignedDuration::from_millis(more)
}

/// How long a receiver may ask to be left alone at most. Whatever waits is dropped after that anyway.
fn asked(attempt: Attempt) -> Option<SignedDuration> {
    attempt.wait.map(|wait| wait.min(DAY))
}

/// A Channel that was just stopped, for the email to the Owners and Admins.
pub(super) struct Stopped {
    organisation: Organisation,
    project: i64,
    project_name: String,
    channel: String,
    stop: Stop,
    to: Vec<String>,
}

impl Stopped {
    /// One email for each Owner and Admin.
    pub fn emails(&self, links: &Links) -> Vec<Email> {
        let address = format!("/projects/{}/notifications", self.project);
        let page = links.with_origin(&links.in_organisation(&self.organisation, &address));
        let Self {
            project_name,
            channel,
            ..
        } = self;
        let text = format!(
            "Warder stopped sending Notifications to the Channel {channel} of {project_name}.\n\n\
            {}\n\n\
            Nothing is sent to it until an Owner or Admin resumes it, on the Notifications tab of the Project:\n\
            {page}\n",
            self.stop.explained(),
        );
        let subject = format!("The Channel {channel} of {project_name} was stopped");
        let emails = self.to.iter().map(|to| Email {
            to: to.clone(),
            subject: subject.clone(),
            text: text.clone(),
        });
        emails.collect()
    }
}

/// Records what came of an attempt to send to `channel`: what the receiver asked for, and whether the Channel pauses,
/// stops or sends again. A test only ends a pause, and changes nothing else. Returns the Channel if this stopped it.
pub(super) fn settle(
    main: &Transaction<'_>,
    channel: i64,
    attempt: Attempt,
    is_test: bool,
    now: Timestamp,
) -> rusqlite::Result<Option<Stopped>> {
    let found = main
        .query_row(
            "SELECT destination, failures, failing_since FROM channels WHERE id = ?1",
            [channel],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?;
    // It may have been deleted meanwhile.
    let Some((destination, failures, failing_since)) = found else {
        return Ok(None);
    };
    let now_ms = now.as_millisecond();
    if let Some(wait) = asked(attempt) {
        main.prepare_cached(
            "INSERT INTO destinations (key, asked_until) VALUES (?1, ?2)
            ON CONFLICT DO UPDATE SET asked_until = max(coalesce(asked_until, 0), excluded.asked_until)",
        )?
        .execute((&destination, (now + wait).as_millisecond()))?;
    }
    // What nobody waits for any more.
    main.prepare_cached(
        "DELETE FROM destinations WHERE coalesce(asked_until, 0) <= ?1 AND coalesce(next_at, 0) <= ?1",
    )?
    .execute([now_ms])?;

    let outcome = attempt.outcome;
    match (verdict(outcome), is_test) {
        (Verdict::Delivered, _) => {
            main.prepare_cached(
                "UPDATE channels SET digest_next = digest_next OR failures > 0, failures = 0,
                    failing_since = NULL, failed_with = NULL, paused_until = NULL
                WHERE id = ?1",
            )?
            .execute([channel])?;
            Ok(None)
        }
        (_, true) => Ok(None),
        (Verdict::Temporary, false) => {
            let since = failing_since.unwrap_or(now_ms);
            if now_ms - since >= DAY.as_millis() as i64 {
                return stop(main, channel, Stop::FailedForADay(outcome), now);
            }
            let failures = failures + 1;
            let pause = pause_after(failures).max(asked(attempt).unwrap_or_default());
            main.prepare_cached(
                "UPDATE channels SET failures = ?2, failing_since = ?3, failed_with = ?4, paused_until = ?5
                WHERE id = ?1",
            )?
            .execute((
                channel,
                failures,
                since,
                to_json(&outcome),
                (now + pause).as_millisecond(),
            ))?;
            Ok(None)
        }
        (Verdict::Permanent, false) => stop(main, channel, Stop::Refused(outcome), now),
    }
}

/// Stops `channel`, unless it was already, and finds whom to tell.
fn stop(
    main: &Transaction<'_>,
    channel: i64,
    stop: Stop,
    now: Timestamp,
) -> rusqlite::Result<Option<Stopped>> {
    let outcome = match stop {
        Stop::Refused(outcome) | Stop::FailedForADay(outcome) => outcome,
    };
    let stopped = main.execute(
        "UPDATE channels SET stopped_at = ?2, stopped_for = ?3, failed_with = ?4, paused_until = NULL
        WHERE id = ?1 AND stopped_at IS NULL",
        (channel, now.as_millisecond(), to_json(&stop), to_json(&outcome)),
    )?;
    if stopped == 0 {
        return Ok(None);
    }
    let (organisation, project, project_name, channel_name) = main.query_row(
        "SELECT organisations.id, organisations.name, organisations.requires_2fa, projects.id, projects.name,
            channels.name
        FROM channels
        JOIN projects ON projects.id = channels.project_id
        JOIN organisations ON organisations.id = channels.organisation_id
        WHERE channels.id = ?1",
        [channel],
        |row| {
            let organisation = Organisation {
                id: row.get(0)?,
                name: row.get(1)?,
                requires_2fa: row.get(2)?,
            };
            Ok((organisation, row.get(3)?, row.get(4)?, row.get(5)?))
        },
    )?;
    let mut query = main.prepare_cached(
        "SELECT users.email FROM members JOIN users ON users.id = members.user_id
        WHERE members.organisation_id = ?1 AND members.role IN ('owner', 'admin') ORDER BY users.email",
    )?;
    let to = query.query_map([organisation.id], |row| row.get(0))?;
    Ok(Some(Stopped {
        to: to.collect::<Result<_, _>>()?,
        organisation,
        project,
        project_name,
        channel: channel_name,
        stop,
    }))
}

/// When `channel` may send next, as far as its own spacing goes, and takes the turn if that is now. Returns `None` if it
/// took it. A test takes it at once, and only counts.
pub(super) fn take_turn(
    main: &Transaction<'_>,
    channel: i64,
    is_test: bool,
    now: Timestamp,
) -> rusqlite::Result<Option<Timestamp>> {
    let sql = "SELECT spaced_until FROM channels WHERE id = ?1";
    let spaced: Option<i64> = main.query_row(sql, [channel], |row| row.get(0))?;
    let now_ms = now.as_millisecond();
    if let Some(next) = next_in_turn(spaced)
        && next > now_ms
        && !is_test
    {
        return Ok(Some(timestamp(0, next)?));
    }
    let spaced = spaced.unwrap_or(now_ms).max(now_ms) + SPACING.as_millis() as i64;
    let sql = "UPDATE channels SET spaced_until = ?2 WHERE id = ?1";
    main.prepare_cached(sql)?.execute((channel, spaced))?;
    Ok(None)
}

/// When a Channel may send next, from its `spaced_until`.
pub(super) fn next_in_turn(spaced_until: Option<i64>) -> Option<i64> {
    let ahead = (SPACING * (QUICKLY - 1)).as_millis() as i64;
    spaced_until.map(|spaced| spaced - ahead)
}

/// Why a Channel that is on does not send, from the columns of `channels` from `first` on: `stopped_at`,
/// `stopped_for`, `paused_until`, `failed_with`, `spaced_until`, and then the `asked_until` of its destination.
/// Spacing only matters if something `waits`.
pub(super) fn held_back(
    row: &Row<'_>,
    first: usize,
    now: Timestamp,
    waits: bool,
) -> rusqlite::Result<Option<HeldBack>> {
    let at = |column: usize| -> rusqlite::Result<Option<Timestamp>> {
        let value: Option<i64> = row.get(column)?;
        value.map(|value| timestamp(column, value)).transpose()
    };
    if let (Some(at), Some(stop)) = (at(first)?, from_json(row, first + 1)?) {
        return Ok(Some(HeldBack::Stopped { at, stop }));
    }
    let failed_with = from_json(row, first + 3)?;
    if let (Some(until), Some(after)) = (at(first + 2)?, failed_with)
        && until > now
    {
        return Ok(Some(HeldBack::Paused { until, after }));
    }
    if let Some(until) = at(first + 5)?
        && until > now
    {
        return Ok(Some(HeldBack::Asked { until }));
    }
    let spaced = next_in_turn(row.get(first + 4)?);
    let spaced = spaced.map(|at| timestamp(first + 4, at)).transpose()?;
    match spaced {
        Some(until) if waits && until > now => Ok(Some(HeldBack::Spaced { until })),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_pause_is_about_twice_as_long_up_to_an_hour() {
        for (failures, seconds) in [(1, 2), (2, 4), (3, 8), (11, 2048), (12, 3600), (40, 3600)] {
            for _ in 0..100 {
                let pause = pause_after(failures).as_secs_f64();
                let seconds = f64::from(seconds);
                assert!(
                    (seconds..=seconds * 1.25).contains(&pause),
                    "{failures}: {pause}"
                );
            }
        }
    }

    #[test]
    fn only_what_would_fail_again_stops_a_channel() {
        let of = |status| verdict(Outcome::Answered(status));
        assert_eq!(of(204), Verdict::Delivered);
        for status in [500, 502, 503, 429, 408, 425] {
            assert_eq!(of(status), Verdict::Temporary, "{status}");
        }
        for status in [301, 400, 401, 403, 404, 410, 413] {
            assert_eq!(of(status), Verdict::Permanent, "{status}");
        }
        assert_eq!(
            verdict(Outcome::Failed(Problem::TimeIsUp)),
            Verdict::Temporary
        );
        assert_eq!(
            verdict(Outcome::Failed(Problem::Blocked)),
            Verdict::Permanent
        );
    }
}
