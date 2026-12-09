//! Archiving a Project, and unarchiving it (ADR 0012). Ingest asks from memory whether one is archived.

use rusqlite::Transaction;

use super::{Closed, Project, Projects};
use crate::{
    cron_monitors::{Changed, CronMonitors},
    notifications::{self, Channels},
    people::Member,
    storage,
};

impl Projects {
    /// Archives `project`, as `member` wants. In the same transaction its Cron Monitors stop expecting runs, and the
    /// Notifications that wait for its Channels are dropped. Tests of those are ended after the commit. Returns whether
    /// it was active until now.
    pub async fn archive(
        &self,
        project: &Project,
        member: &Member,
        cron_monitors: &CronMonitors,
        channels: &Channels,
    ) -> Result<bool, storage::Error> {
        let (id, now, of) = (project.id, self.clock.now(), project.clone());
        let by = member.clone();
        let stopping = cron_monitors.clone();
        let archive = move |main: &Transaction<'_>| {
            let archived = main.execute(
                "UPDATE projects SET archived_at = ?2, archived_by = ?3, archived_by_name = ?4
                WHERE id = ?1 AND archived_at IS NULL AND deleted_at IS NULL",
                (id, now.as_millisecond(), by.id, &by.user.name),
            )?;
            if archived == 0 {
                return Ok(None);
            }
            let changed = stopping.stop_all(main, id, &by)?;
            let tested = notifications::drop_waiting(main, id)?;
            Ok::<_, storage::Error>(Some((changed, tested)))
        };
        let (archived, cron_monitors, channels) =
            (self.closed.clone(), cron_monitors.clone(), channels.clone());
        let follow = move |done: &Option<(Changed, Vec<i64>)>| {
            if let Some((changed, tested)) = done {
                archived.set(&of, Some(Closed::Archived));
                cron_monitors.changed(changed);
                channels.interrupt_tests(tested);
            }
        };
        let done = self.storage.write_then(archive, follow).await?;
        if done.is_some() {
            let by = &member.user.email;
            tracing::info!(project = id, by, "archived a Project");
        }
        Ok(done.is_some())
    }

    /// Lets `project` take data again, with the same DSN. Its Cron Monitors wait for their first Check-in. Returns whether
    /// it was archived until now.
    pub async fn unarchive(
        &self,
        project: &Project,
        member: &Member,
    ) -> Result<bool, storage::Error> {
        let (id, of) = (project.id, project.clone());
        let unarchive = move |main: &Transaction<'_>| {
            let unarchived = main.execute(
                "UPDATE projects SET archived_at = NULL, archived_by = NULL, archived_by_name = NULL
                WHERE id = ?1 AND archived_at IS NOT NULL AND deleted_at IS NULL",
                [id],
            )?;
            Ok::<_, storage::Error>(unarchived == 1)
        };
        let archived = self.closed.clone();
        let follow = move |unarchived: &bool| {
            if *unarchived {
                archived.set(&of, None);
            }
        };
        let unarchived = self.storage.write_then(unarchive, follow).await?;
        if unarchived {
            let by = &member.user.email;
            tracing::info!(project = id, by, "unarchived a Project");
        }
        Ok(unarchived)
    }
}
