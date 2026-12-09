//! Archiving a Project, and unarchiving it (ADR 0012). Ingest asks from memory whether one is archived.

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
};

use rusqlite::Transaction;

use super::{Project, Projects};
use crate::{
    cron_monitors::{Changed, CronMonitors},
    notifications::{self, Channels},
    people::{Member, Organisation},
    storage,
};

/// The Archived Projects of the installation, each with the id of its Organisation. Cloning it gives the same one. Only
/// the writer changes it, right after each commit.
#[derive(Clone)]
pub struct ArchivedIds(Arc<RwLock<HashMap<i64, i64>>>);

impl ArchivedIds {
    pub fn load(transaction: &Transaction<'_>) -> Result<Self, storage::Error> {
        let sql = "SELECT id, organisation_id FROM projects WHERE archived_at IS NOT NULL";
        let mut query = transaction.prepare(sql)?;
        let ids = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let ids = ids.collect::<Result<_, _>>()?;
        Ok(Self(Arc::new(RwLock::new(ids))))
    }

    /// The id of the Organisation of `project`, if that is archived.
    fn organisation_of(&self, project: i64) -> Option<i64> {
        let ids = self.0.read().unwrap_or_else(PoisonError::into_inner);
        ids.get(&project).copied()
    }

    fn set(&self, project: &Project, is_archived: bool) {
        let mut ids = self.0.write().unwrap_or_else(PoisonError::into_inner);
        match is_archived {
            true => ids.insert(project.id, project.organisation_id),
            false => ids.remove(&project.id),
        };
    }
}

impl Projects {
    /// Whether the Project with the id `project` is archived. It is answered from memory, and changes there right after
    /// the commit.
    pub fn is_archived(&self, project: i64) -> bool {
        self.archived.organisation_of(project).is_some()
    }

    /// The same, for a Project of `organisation`. Any other is not.
    pub fn is_archived_in(&self, organisation: &Organisation, project: i64) -> bool {
        self.archived.organisation_of(project) == Some(organisation.id)
    }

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
                WHERE id = ?1 AND archived_at IS NULL",
                (id, now.as_millisecond(), by.id, &by.user.name),
            )?;
            if archived == 0 {
                return Ok(None);
            }
            let changed = stopping.stop_all(main, id, &by)?;
            let tested = notifications::drop_waiting(main, id)?;
            Ok::<_, storage::Error>(Some((changed, tested)))
        };
        let (archived, cron_monitors, channels) = (
            self.archived.clone(),
            cron_monitors.clone(),
            channels.clone(),
        );
        let follow = move |done: &Option<(Changed, Vec<i64>)>| {
            if let Some((changed, tested)) = done {
                archived.set(&of, true);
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
                WHERE id = ?1 AND archived_at IS NOT NULL",
                [id],
            )?;
            Ok::<_, storage::Error>(unarchived == 1)
        };
        let archived = self.archived.clone();
        let follow = move |unarchived: &bool| {
            if *unarchived {
                archived.set(&of, false);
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
