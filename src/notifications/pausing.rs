//! What becomes of a Channel after each attempt (ADR 0024). A temporary failure pauses the whole Channel, from 2 seconds
//! doubling up to an hour, and never for less than the receiver asks; then one Notification tests it, and a success ends
//! the pause. A permanent error stops it at once, and so do 24 hours of failures without a success. A stopped Channel
//! sends nothing until an Owner or Admin resumes it, and they are emailed when it stops.
//!
//! Spacing belongs to the exact destination: Channels that send to the same one share the least time between two messages,
//! and what the receiver asked for. A provider that says it limits the server's own address pauses every Channel of it,
//! in every Organisation; that is no failure of theirs, and then one Notification tests it.
//!
//! The installation's mail server is shared in the same way: through it, only a permanent refusal of the recipient is a
//! Channel's failure (ADR 0023). Whatever else fails is the server's, so every email through it pauses, behind the row
//! `limited:email`, from 2 seconds doubling up to an hour; then one email tests it. Once an Operator sets another mail
//! server (ADR 0033), nothing waits because of the last.
//!
//! Everything here is stored, with the Channel or its destination, so a restart forgets no pause.

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};

use super::{
    Attempt, HeldBack, Kind, LIMITED, Outcome,
    email::{is_through_installation, through_installation},
    from_json, to_json,
};
use crate::{
    links::Links,
    mailer::{Email, Mailer, Step},
    outbound::Problem,
    people::Organisation,
    storage::timestamp,
};

/// The first pause, which doubles with each failure in a row.
const FIRST_PAUSE: SignedDuration = SignedDuration::from_secs(2);
const LONGEST_PAUSE: SignedDuration = SignedDuration::from_hours(1);

/// How long failures without a success stop a Channel, and how long a Notification waits before it is dropped.
pub(super) const DAY: SignedDuration = SignedDuration::from_hours(24);

/// Each Channel may send this many quickly, and then one every [`SPACING`].
const QUICKLY: i32 = 5;
pub(super) const SPACING: SignedDuration = SignedDuration::from_secs(10);

/// How long one Notification has to test a provider that limited this server, before another may.
const TESTING_PROVIDER: SignedDuration = SignedDuration::from_secs(30);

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
        Outcome::Answered(200..=299) | Outcome::Mailed => Verdict::Delivered,
        // A mail server says "not now" with a code that starts with 4.
        Outcome::MailRefused {
            code: Some(400..=499),
            ..
        }
        | Outcome::MailFailed { .. } => Verdict::Temporary,
        Outcome::MailRefused { .. } => Verdict::Permanent,
        // Not the Channel's fault, and only the Operator can change it.
        Outcome::NoMailServer => Verdict::Temporary,
        // Too early, too many, or not now.
        Outcome::Answered(408 | 425 | 429) => Verdict::Temporary,
        // Gone, refused, or sent elsewhere.
        Outcome::Answered(300..=499) => Verdict::Permanent,
        Outcome::Answered(_) => Verdict::Temporary,
        // Only the Operator can change these.
        Outcome::Failed(Problem::Blocked | Problem::Unencrypted | Problem::NotListed) => {
            Verdict::Permanent
        }
        // Never the Channel's fault: `settle` lets it wait with the others.
        Outcome::Failed(_) | Outcome::Limited => Verdict::Temporary,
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
    /// The id of the Organisation of the Channel.
    pub fn organisation_id(&self) -> i64 {
        self.organisation.id
    }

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

/// An attempt through the installation's mail server, which an Operator can change while it is under way.
pub(super) struct ThroughInstallation {
    mailer: Mailer,
    /// The [`Mailer::changes`] as it began.
    changes: u64,
}

impl ThroughInstallation {
    /// `None` for an attempt to a `destination` that is reached in another way.
    pub fn begin(mailer: &Mailer, destination: &str) -> Option<Self> {
        is_through_installation(destination).then(|| Self {
            mailer: mailer.clone(),
            changes: mailer.changes(),
        })
    }

    /// Whether the mail server was changed since, so that a failure says nothing of the one there is now. Ask on the
    /// writer.
    pub fn is_outdated(&self) -> bool {
        self.mailer.changes() != self.changes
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
            &format!(
                "SELECT destination, failures, failing_since, {LIMITED} FROM channels WHERE id = ?1"
            ),
            [channel],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    // It may have been deleted meanwhile.
    let Some((destination, failures, failing_since, limited)) = found else {
        return Ok(None);
    };
    let now_ms = now.as_millisecond();
    if is_through_installation(&destination) {
        if is_the_servers(attempt.outcome) {
            pause_mail_server(main, &limited, attempt.outcome, now)?;
            return Ok(None);
        }
        // It works.
        let sql = "DELETE FROM destinations WHERE key = ?1";
        main.prepare_cached(sql)?.execute([&limited])?;
    }
    match attempt.outcome {
        // Every Channel of the provider waits, and none of them failed.
        Outcome::Limited => {
            let until = now + asked(attempt).unwrap_or_default();
            main.prepare_cached(
                "INSERT INTO destinations (key, asked_until) VALUES (?1, ?2)
                ON CONFLICT DO UPDATE SET asked_until = max(coalesce(asked_until, 0), excluded.asked_until),
                    next_at = NULL",
            )?
            .execute((&limited, until.as_millisecond()))?;
            return Ok(None);
        }
        // The provider took it or refused it for reasons of its own, so it no longer limits this server, if it did.
        Outcome::Answered(_) => {
            let sql = "DELETE FROM destinations WHERE key = ?1 AND next_at IS NOT NULL";
            main.prepare_cached(sql)?.execute([&limited])?;
        }
        // Another may test it.
        Outcome::Failed(_)
        | Outcome::Mailed
        | Outcome::MailRefused { .. }
        | Outcome::MailFailed { .. }
        | Outcome::NoMailServer => {
            let sql = "UPDATE destinations SET next_at = NULL WHERE key = ?1";
            main.prepare_cached(sql)?.execute([&limited])?;
        }
    }
    if let Some(wait) = asked(attempt) {
        main.prepare_cached(
            "INSERT INTO destinations (key, asked_until) VALUES (?1, ?2)
            ON CONFLICT DO UPDATE SET asked_until = max(coalesce(asked_until, 0), excluded.asked_until)",
        )?
        .execute((&destination, (now + wait).as_millisecond()))?;
    }
    // What nobody waits for any more. A provider that limited this server is kept until a Notification tested it.
    main.prepare_cached(
        "DELETE FROM destinations WHERE coalesce(asked_until, 0) <= ?1 AND coalesce(next_at, 0) <= ?1
            AND key NOT LIKE 'limited:%'",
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

/// Whether what came of an email through the installation's mail server is the server's failure, and not the Channel's:
/// all but a delivery and a refusal of the recipient. One that says "not now" for this recipient only is the Channel's.
fn is_the_servers(outcome: Outcome) -> bool {
    !matches!(
        outcome,
        Outcome::Mailed
            | Outcome::MailRefused {
                step: Step::Recipient,
                ..
            }
    )
}

/// Pauses every email through the installation's mail server, behind the row `limited`, for longer with each failure in a
/// row, and keeps what came of this one for the pages.
fn pause_mail_server(
    main: &Transaction<'_>,
    limited: &str,
    outcome: Outcome,
    now: Timestamp,
) -> rusqlite::Result<()> {
    let sql = "SELECT failures FROM destinations WHERE key = ?1";
    let failures: Option<i64> = main
        .prepare_cached(sql)?
        .query_row([limited], |row| row.get(0))
        .optional()?;
    let failures = failures.unwrap_or_default() + 1;
    let until = now + pause_after(failures);
    main.prepare_cached(
        "INSERT INTO destinations (key, asked_until, failures, failed_with) VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT DO UPDATE SET asked_until = excluded.asked_until, next_at = NULL, failures = excluded.failures,
            failed_with = excluded.failed_with",
    )?
    .execute((limited, until.as_millisecond(), failures, to_json(&outcome)))?;
    tracing::warn!(
        failures,
        ?outcome,
        "the mail server failed, so every Notification email waits"
    );
    Ok(())
}

/// Forgets every pause that the installation's mail server caused, as there is another now. What waited goes out together.
pub(crate) fn mail_server_changed(main: &Transaction<'_>) -> rusqlite::Result<()> {
    main.execute("DELETE FROM destinations WHERE key = 'limited:email'", [])?;
    main.execute(
        "UPDATE channels SET digest_next = 1, failures = 0, failing_since = NULL, failed_with = NULL,
            paused_until = NULL
        WHERE destination = ?1 AND failures > 0 AND stopped_at IS NULL",
        [through_installation()],
    )?;
    Ok(())
}

/// Forgets the pause that began because there was no mail server, once there is one after a start.
pub(super) fn mail_server_found(main: &Transaction<'_>) -> rusqlite::Result<()> {
    let sql = "DELETE FROM destinations WHERE key = 'limited:email' AND failed_with = ?1";
    main.execute(sql, [to_json(&Outcome::NoMailServer)])
        .map(drop)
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
            channels.name, organisations.public_id
        FROM channels
        JOIN projects ON projects.id = channels.project_id
        JOIN organisations ON organisations.id = channels.organisation_id
        WHERE channels.id = ?1",
        [channel],
        |row| {
            let organisation = Organisation {
                id: row.get(0)?,
                public_id: row.get(6)?,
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

/// Until when `channel` may not send, as far as its destination and its provider go: what the receiver asked for, the
/// time between two messages, and a provider that limits this server. `None` if it may send now.
pub(super) fn destination_waits(
    main: &Transaction<'_>,
    channel: i64,
    now: Timestamp,
) -> rusqlite::Result<Option<Timestamp>> {
    let until: Option<i64> = main.query_row(
        &format!(
            "SELECT max(
                coalesce((SELECT max(coalesce(asked_until, 0), coalesce(next_at, 0)) FROM destinations
                    WHERE key = destination), 0),
                coalesce((SELECT max(coalesce(asked_until, 0), coalesce(next_at, 0)) FROM destinations
                    WHERE key = {LIMITED}), 0)
            ) FROM channels WHERE id = ?1"
        ),
        [channel],
        |row| row.get(0),
    )?;
    let until = until.filter(|until| *until > now.as_millisecond());
    until.map(|until| timestamp(0, until)).transpose()
}

/// Starts a send to `channel`, of the kind `kind`, once `destination_waits` said it may: the next to its destination waits
/// for the time between two, and if its provider limited this server, this one tests it and the others wait.
pub(super) fn take_destination(
    main: &Transaction<'_>,
    channel: i64,
    kind: Kind,
    now: Timestamp,
) -> rusqlite::Result<()> {
    let gap = kind.gap();
    if gap.is_positive() {
        main.prepare_cached(
            "INSERT INTO destinations (key, next_at) SELECT destination, ?2 FROM channels WHERE id = ?1
            ON CONFLICT DO UPDATE SET next_at = max(coalesce(next_at, 0), excluded.next_at)",
        )?
        .execute((channel, (now + gap).as_millisecond()))?;
    }
    main.prepare_cached(&format!(
        "UPDATE destinations SET next_at = ?2 WHERE key = (SELECT {LIMITED} FROM channels WHERE id = ?1)"
    ))?
    .execute((channel, (now + TESTING_PROVIDER).as_millisecond()))?;
    Ok(())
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
/// `stopped_for`, `paused_until`, `failed_with`, `spaced_until`, and then the `asked_until` of its destination and until
/// when its provider limits this server.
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
    if let Some(until) = at(first + 6)?
        && until > now
    {
        return Ok(Some(HeldBack::Limited { until }));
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
