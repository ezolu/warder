//! Closing an Organisation, and opening it again (ADR 0018), which only an Extension does. While it is closed, ingest
//! refuses all it is sent, its pages are shut, and nothing about it is sent; its data is kept, and expires by age.

use rusqlite::Transaction;

use super::Projects;
use crate::{
    cron_monitors::{Changed, CronMonitors},
    notifications::{self, Channels},
    people::People,
    storage,
};

/// What closing an Organisation needs besides the Projects.
pub struct Closing<'a> {
    pub cron_monitors: &'a CronMonitors,
    pub channels: &'a Channels,
    pub people: &'a People,
}

impl Projects {
    /// Closes the Organisation with the id `organisation`. In the same transaction its Cron Monitors stop expecting runs,
    /// and the Notifications that wait for its Channels are dropped. Tests of those are ended after the commit, and so is
    /// whatever a Member has open. Its Projects stay as they are, archived, pending deletion or neither. Returns whether
    /// it was open until now; an Organisation that does not exist is not.
    pub async fn close_organisation(
        &self,
        organisation: i64,
        closing: Closing<'_>,
    ) -> Result<bool, storage::Error> {
        let (now, stopping) = (self.clock.now(), closing.cron_monitors.clone());
        let close = move |main: &Transaction<'_>| {
            let closed = main.execute(
                "UPDATE organisations SET closed_at = ?2 WHERE id = ?1 AND closed_at IS NULL",
                (organisation, now.as_millisecond()),
            )?;
            if closed == 0 {
                return Ok(None);
            }
            let changed = stopping.expect_nothing_in(main, organisation)?;
            let tested = notifications::drop_waiting_in(main, organisation)?;
            Ok::<_, storage::Error>(Some((changed, tested)))
        };
        let organisations = self.closed.organisations.clone();
        let (cron_monitors, channels) = (closing.cron_monitors.clone(), closing.channels.clone());
        let people = closing.people.clone();
        let follow = move |done: &Option<(Changed, Vec<i64>)>| {
            if let Some((changed, tested)) = done {
                organisations.set(organisation, true);
                cron_monitors.changed(changed);
                channels.interrupt_tests(tested);
                people.may_have_changed();
            }
        };
        let done = self.storage.write_then(close, follow).await?;
        if done.is_some() {
            tracing::info!(organisation, "closed an Organisation");
        }
        Ok(done.is_some())
    }

    /// Opens the Organisation with the id `organisation` again: the same DSNs take data, and its pages open. Its Cron
    /// Monitors wait for their next Check-in. Returns whether it was closed until now.
    pub async fn open_organisation(
        &self,
        organisation: i64,
        people: &People,
    ) -> Result<bool, storage::Error> {
        let open = move |main: &Transaction<'_>| {
            let opened = main.execute(
                "UPDATE organisations SET closed_at = NULL WHERE id = ?1 AND closed_at IS NOT NULL",
                [organisation],
            )?;
            Ok::<_, storage::Error>(opened == 1)
        };
        let (organisations, people) = (self.closed.organisations.clone(), people.clone());
        let follow = move |opened: &bool| {
            if *opened {
                organisations.set(organisation, false);
                people.may_have_changed();
            }
        };
        let opened = self.storage.write_then(open, follow).await?;
        if opened {
            tracing::info!(organisation, "opened an Organisation again");
        }
        Ok(opened)
    }
}
