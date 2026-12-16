//! The emails that an Extension sends, which wait on disk in `emails_due` until the mail server has taken each. They are
//! kept in the transaction of the Extension's own change, so that one is due exactly when that change was made, and
//! each is deleted as soon as the mail server has taken it: a restart neither sends one again nor loses it, but for one
//! that the mail server took in the moment before a crash.
//!
//! They have their turn only when none of the core's own waits, one at a time, so that however many there are, they
//! hold up a password reset or an Invitation by one email at most. One that the mail server refuses for good is dropped
//! at once. While the server runs without a mail server, those it kept wait, and go out once one is set again.

use std::{sync::Arc, time::Duration};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};
use tokio::sync::Notify;

use super::{Email, Of};
use crate::{
    Clock,
    storage::{Error, Storage},
};

/// After an email that the mail server did not take, how long the next one waits, so that a mail server that is down is
/// not asked again and again.
pub(super) const PAUSE: Duration = Duration::from_secs(60);

/// How long an email that the mail server did not take waits before it is tried again at most. Until then, it waits
/// twice as long after each failure, from [`PAUSE`] on.
const LONGEST_WAIT: SignedDuration = SignedDuration::from_hours(1);

/// After so many failures, which take more than a day, an email is dropped.
pub(super) const MOST_FAILURES: i64 = 30;

/// Keeps `email`, `of` someone, to be sent once `transaction` commits.
pub(crate) fn keep(
    transaction: &Transaction<'_>,
    of: Of,
    email: &Email,
    now: Timestamp,
) -> rusqlite::Result<()> {
    let organisation = match of {
        Of::User => None,
        Of::Organisation(id) => Some(id),
    };
    let sql = "INSERT INTO emails_due (organisation_id, to_address, subject, text, not_before)
        VALUES (?1, ?2, ?3, ?4, ?5)";
    let values = (organisation, &email.to, &email.subject, &email.text);
    transaction.execute(
        sql,
        (values.0, values.1, values.2, values.3, now.as_millisecond()),
    )?;
    Ok(())
}

/// One that is due.
pub(super) struct Due {
    pub id: i64,
    pub of: Of,
    pub email: Email,
    pub failures: i64,
}

/// Finds the emails that are due, in turn.
#[derive(Clone)]
pub(crate) struct Waiting {
    storage: Storage,
    clock: Clock,
    /// Woken when one may have been added.
    added: Arc<Notify>,
}

impl Waiting {
    pub(super) fn new(storage: Storage, clock: Clock) -> Self {
        Self {
            storage,
            clock,
            added: Arc::default(),
        }
    }

    /// Tells it that an email may have been kept.
    pub(crate) fn added(&self) {
        self.added.notify_one();
    }

    /// Returns the next email that is due, once there is one and it is not before `paused_until`. Dropping it loses
    /// nothing.
    pub(super) async fn next(&self, paused_until: Option<Timestamp>) -> Due {
        if let Some(until) = paused_until {
            self.clock.sleep_until(until).await;
        }
        loop {
            let first = self.storage.read(first).await;
            match first {
                Ok(Some((due, not_before))) if not_before <= self.clock.now() => return due,
                Ok(Some((_, not_before))) => {
                    tokio::select! {
                        () = self.clock.sleep_until(not_before) => {}
                        () = self.added.notified() => {}
                    }
                }
                Ok(None) => self.added.notified().await,
                Err(error) => {
                    tracing::error!(%error, "the emails that are due could not be read");
                    let later = self.clock.now() + PAUSE;
                    tokio::select! {
                        () = self.clock.sleep_until(later) => {}
                        () = self.added.notified() => {}
                    }
                }
            }
        }
    }

    /// Deletes the email with the id `id`, which was sent or is not to be.
    pub(super) async fn settle(&self, id: i64) {
        let delete = move |transaction: &Transaction<'_>| {
            transaction.execute("DELETE FROM emails_due WHERE id = ?1", [id])?;
            Ok::<_, Error>(())
        };
        if let Err(error) = self.storage.write(delete).await {
            tracing::error!(%error, "an email that is settled could not be deleted, and may be sent again");
        }
    }

    /// Has `due`, which the mail server did not take, wait for its next try, or drops it after [`MOST_FAILURES`].
    pub(super) async fn failed(&self, due: &Due) {
        let failures = due.failures + 1;
        if failures >= MOST_FAILURES {
            tracing::error!(
                to = due.email.to,
                subject = due.email.subject,
                "the mail server did not take an email of the Extension for more than a day, which is dropped"
            );
            return self.settle(due.id).await;
        }
        let doubled = PAUSE.as_secs() << (failures - 1).min(16);
        let wait = SignedDuration::from_secs(i64::try_from(doubled).unwrap_or(i64::MAX));
        let not_before = self.clock.now() + wait.min(LONGEST_WAIT);
        let id = due.id;
        let wait = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE emails_due SET failures = ?2, not_before = ?3 WHERE id = ?1";
            transaction.execute(sql, (id, failures, not_before.as_millisecond()))?;
            Ok::<_, Error>(())
        };
        if let Err(error) = self.storage.write(wait).await {
            tracing::error!(%error, "an email that was not sent could not wait for its next try");
        }
    }
}

/// The email that is next in turn, and when it may be sent.
fn first(transaction: &Transaction<'_>) -> Result<Option<(Due, Timestamp)>, Error> {
    let sql = "SELECT id, organisation_id, to_address, subject, text, failures, not_before FROM emails_due
        ORDER BY not_before, id LIMIT 1";
    let row = transaction.query_row(sql, [], |row| {
        let organisation: Option<i64> = row.get(1)?;
        let due = Due {
            id: row.get(0)?,
            of: organisation.map_or(Of::User, Of::Organisation),
            email: Email {
                to: row.get(2)?,
                subject: row.get(3)?,
                text: row.get(4)?,
            },
            failures: row.get(5)?,
        };
        Ok((due, row.get::<_, i64>(6)?))
    });
    let Some((due, not_before)) = row.optional()? else {
        return Ok(None);
    };
    let not_before = Timestamp::from_millisecond(not_before).unwrap_or(Timestamp::MIN);
    Ok(Some((due, not_before)))
}
