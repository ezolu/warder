//! Closing an Organisation, and opening it again (ADR 0018), which only an Extension does. While it is closed, ingest
//! refuses all it is sent, its pages are shut, and nothing about it is sent; its data is kept, and expires by age.

use rusqlite::Transaction;

use super::Projects;
use crate::{
    cron_monitors::{Changed, CronMonitors},
    notifications::{self, Channels},
    storage,
};

/// What closing or opening an Organisation in a transaction did, which those that hold it in memory are told of once that
/// commits, with [`Projects::follow_turn`], and never if it rolls back.
pub enum Turned {
    Closed {
        organisation: i64,
        cron_monitors: Changed,
        /// The Channels whose tests are ended.
        tested: Vec<i64>,
    },
    Opened {
        organisation: i64,
    },
}

impl Projects {
    /// Closes the Organisation with the id `organisation` in the transaction `main`. In the same transaction its Cron
    /// Monitors stop expecting runs, and the Notifications that wait for its Channels are dropped. Its Projects stay as
    /// they are, archived, pending deletion or neither. Returns what to follow once it commits, if it was open until now;
    /// an Organisation that does not exist is not.
    pub fn close_organisation_in(
        &self,
        main: &Transaction<'_>,
        organisation: i64,
        cron_monitors: &CronMonitors,
    ) -> Result<Option<Turned>, storage::Error> {
        let closed = main.execute(
            "UPDATE organisations SET closed_at = ?2 WHERE id = ?1 AND closed_at IS NULL",
            (organisation, self.clock.now().as_millisecond()),
        )?;
        if closed == 0 {
            return Ok(None);
        }
        Ok(Some(Turned::Closed {
            organisation,
            cron_monitors: cron_monitors.expect_nothing_in(main, organisation)?,
            tested: notifications::drop_waiting_in(main, organisation)?,
        }))
    }

    /// Opens the Organisation with the id `organisation` again in the transaction `main`: the same DSNs take data, and its
    /// pages open. Its Cron Monitors wait for their next Check-in. Returns what to follow once it commits, if it was closed
    /// until now.
    pub fn open_organisation_in(
        main: &Transaction<'_>,
        organisation: i64,
    ) -> Result<Option<Turned>, storage::Error> {
        let opened = main.execute(
            "UPDATE organisations SET closed_at = NULL WHERE id = ?1 AND closed_at IS NOT NULL",
            [organisation],
        )?;
        Ok((opened == 1).then_some(Turned::Opened { organisation }))
    }

    /// Follows `turned` in memory, once its transaction has committed: ingest refuses or takes the Organisation's data from
    /// now on, and the tests of its Channels end. Whatever a Member has open follows [`crate::people::People`], which the
    /// caller tells.
    pub fn follow_turn(&self, turned: &Turned, cron_monitors: &CronMonitors, channels: &Channels) {
        match turned {
            Turned::Closed {
                organisation,
                cron_monitors: changed,
                tested,
            } => {
                self.closed.organisations.set(*organisation, true);
                cron_monitors.changed(changed);
                channels.interrupt_tests(tested);
                tracing::info!(organisation, "closed an Organisation");
            }
            Turned::Opened { organisation } => {
                self.closed.organisations.set(*organisation, false);
                tracing::info!(organisation, "opened an Organisation again");
            }
        }
    }
}
