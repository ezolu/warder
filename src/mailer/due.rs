//! The emails that an Extension sends, which wait on disk in `emails_due` until the mail server has taken each. They are
//! kept in the transaction of the Extension's own change, so that one is due exactly when that change was made, and
//! each is deleted as soon as the mail server has taken it: a restart neither sends one again nor loses it, but for one
//! that the mail server took in the moment before a crash.
//! One whose delete fails waits in memory to be deleted before any other is read, so that the running server does not
//! send it again.
//!
//! They have their turn only when none of the core's own waits, one at a time, so that however many there are, they
//! hold up a password reset or an Invitation by one email at most. One that the mail server refuses for good is dropped
//! at once. While email is off, those that were kept wait, and go out once there is a mail server again.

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

/// Wakes the lane when an email may have been kept. Cloning it is cheap.
#[derive(Clone, Default)]
pub(crate) struct Added(Arc<Notify>);

impl Added {
    /// Tells it that an email may have been kept.
    pub(crate) fn added(&self) {
        self.0.notify_one();
    }
}

/// Finds the emails that are due, in turn, and settles each.
pub(super) struct Lane {
    storage: Storage,
    clock: Clock,
    added: Added,
    /// The emails that were sent, or are not to be, but could not be deleted. Until they are, none is read, so that
    /// none of them is sent again while the server runs.
    unsettled: Vec<i64>,
}

impl Lane {
    pub(super) fn new(storage: Storage, clock: Clock, added: Added) -> Self {
        Self {
            storage,
            clock,
            added,
            unsettled: Vec::new(),
        }
    }

    /// Returns the next email that is due, once there is one and it is not before `paused_until`. Those that could not
    /// be deleted are deleted first, tried again after [`PAUSE`] each time that fails. Dropping it loses nothing.
    pub(super) async fn next(&mut self, paused_until: Option<Timestamp>) -> Due {
        if let Some(until) = paused_until {
            self.clock.sleep_until(until).await;
        }
        loop {
            if !self.unsettled.is_empty() {
                if let Err(error) = self.storage.write(delete(self.unsettled.clone())).await {
                    tracing::error!(%error, "emails that are settled could still not be deleted");
                    self.clock.sleep_until(self.clock.now() + PAUSE).await;
                    continue;
                }
                self.unsettled.clear();
            }
            let first = self.storage.read(first).await;
            match first {
                Ok(Some((due, not_before))) if not_before <= self.clock.now() => return due,
                Ok(Some((_, not_before))) => {
                    tokio::select! {
                        () = self.clock.sleep_until(not_before) => {}
                        () = self.added.0.notified() => {}
                    }
                }
                Ok(None) => self.added.0.notified().await,
                Err(error) => {
                    tracing::error!(%error, "the emails that are due could not be read");
                    let later = self.clock.now() + PAUSE;
                    tokio::select! {
                        () = self.clock.sleep_until(later) => {}
                        () = self.added.0.notified() => {}
                    }
                }
            }
        }
    }

    /// Deletes the email with the id `id`, which was sent or is not to be. If that fails, it is kept in memory and
    /// deleted before the next is read, so that it is not sent again.
    pub(super) async fn settle(&mut self, id: i64) {
        if let Err(error) = self.storage.write(delete(vec![id])).await {
            tracing::error!(%error, "an email that is settled could not be deleted, and is tried again first");
            self.unsettled.push(id);
        }
    }

    /// Has `due`, which the mail server did not take, wait for its next try, or drops it after [`MOST_FAILURES`]. It does
    /// not wait if that mail server is no longer the one there is once this is stored, as `is_current` says.
    pub(super) async fn failed(
        &mut self,
        due: &Due,
        is_current: impl FnOnce() -> bool + Send + 'static,
    ) {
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
            if !is_current() {
                return Ok(());
            }
            let sql = "UPDATE emails_due SET failures = ?2, not_before = ?3 WHERE id = ?1";
            transaction.execute(sql, (id, failures, not_before.as_millisecond()))?;
            Ok::<_, Error>(())
        };
        // If this fails, it is only tried again after the pause, as it was not sent.
        if let Err(error) = self.storage.write(wait).await {
            tracing::error!(%error, "an email that was not sent could not wait for its next try");
        }
    }
}

/// Lets every email that waits for its next try go at once, as if none had been tried.
pub(super) fn try_again(main: &Transaction<'_>, now: Timestamp) -> rusqlite::Result<()> {
    let sql =
        "UPDATE emails_due SET failures = 0, not_before = min(not_before, ?1) WHERE failures > 0";
    main.execute(sql, [now.as_millisecond()]).map(drop)
}

/// Deletes the emails with the ids `ids`.
fn delete(ids: Vec<i64>) -> impl FnOnce(&Transaction<'_>) -> Result<(), Error> + Send + 'static {
    move |transaction| {
        let mut delete = transaction.prepare_cached("DELETE FROM emails_due WHERE id = ?1")?;
        for id in ids {
            delete.execute([id])?;
        }
        Ok(())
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
