//! Deleting a Project, which is then pending deletion until it is purged, and restoring it until then (ADR 0013).
//!
//! While it is pending deletion it behaves as an Archived Project for ingest, Notifications and Cron Monitors, and its
//! pages are closed. [`Project::purged_at`] says when it is purged, which an Owner can make now; `purging.rs` does it.

use rusqlite::{OptionalExtension, Transaction};

use super::{Closed, PENDING_FOR, Project, Projects};
use crate::{
    cron_monitors::{Changed, CronMonitors},
    notifications::{self, Channels},
    people::{Member, MemberProof, ProofError, Role, Unproved},
    storage,
};

/// Why a Project was not deleted.
pub enum DeleteError {
    /// The name that was typed is not the Project's.
    WrongName,
    Unproved(Unproved),
    /// Whoever asked is no Owner, or not any more.
    Forbidden,
    /// Whoever asked has just been removed.
    Gone,
    Storage(storage::Error),
}

impl From<storage::Error> for DeleteError {
    fn from(error: storage::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for DeleteError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

impl From<ProofError> for DeleteError {
    fn from(error: ProofError) -> Self {
        match error {
            ProofError::Unproved(why) => Self::Unproved(why),
            ProofError::Gone => Self::Gone,
            ProofError::Storage(error) => Self::Storage(error),
        }
    }
}

/// A Project that was just deleted, for the emails to the Owners.
pub struct Deletion {
    /// As it is now that it was deleted.
    pub project: Project,
    /// The addresses of every Owner, whoever deleted it too.
    pub owners: Vec<String>,
}

impl Projects {
    /// Deletes `project`, if `typed_name` is its name and `proof` is that of an Owner. In the same transaction its Cron
    /// Monitors stop expecting runs, and what waits for its Channels is dropped, as when it is archived. After the commit,
    /// `tell` runs with what was deleted, even if the caller has gone. Returns `false` if it was pending deletion already.
    pub async fn delete(
        &self,
        project: &Project,
        typed_name: &str,
        proof: MemberProof,
        (cron_monitors, channels): (&CronMonitors, &Channels),
        tell: impl FnOnce(&Deletion) + Send + 'static,
    ) -> Result<bool, DeleteError> {
        let (id, now, typed_name) = (project.id, self.clock.now(), typed_name.trim().to_owned());
        let organisation = project.organisation_id;
        let by_email = proof.member().user.email.clone();
        let stopping = cron_monitors.clone();
        let purge_from = (now + PENDING_FOR).as_millisecond();
        let delete = move |main: &Transaction<'_>| {
            confirm(main, id, &typed_name, &proof)?;
            let by = proof.member();
            let deleted = main.execute(
                "UPDATE projects SET deleted_at = ?2, deleted_by = ?3, deleted_by_name = ?4, purge_from = ?5
                WHERE id = ?1 AND deleted_at IS NULL",
                (id, now.as_millisecond(), by.id, &by.user.name, purge_from),
            )?;
            if deleted == 0 {
                return Ok(None);
            }
            let changed = stopping.stop_all(main, id, by)?;
            let tested = notifications::drop_waiting(main, id)?;
            let project = super::find(main, organisation, id)?.ok_or(DeleteError::Forbidden)?;
            let owners = owners(main, organisation)?;
            let deletion = Deletion { project, owners };
            Ok::<_, DeleteError>(Some((deletion, changed, tested)))
        };
        let (closed, cron_monitors, channels) =
            (self.closed.clone(), cron_monitors.clone(), channels.clone());
        let purges = self.purges.clone();
        let follow = move |done: &Option<(Deletion, Changed, Vec<i64>)>| {
            if let Some((deletion, changed, tested)) = done {
                closed.set(&deletion.project, Some(Closed::PendingDeletion));
                purges.notify_one();
                cron_monitors.changed(changed);
                channels.interrupt_tests(tested);
                tell(deletion);
            }
        };
        let done = self.storage.write_then(delete, follow).await?;
        if done.is_some() {
            tracing::info!(project = id, by = by_email, "deleted a Project");
        }
        Ok(done.is_some())
    }

    /// Lets `project` return as it was before it was deleted: active or archived, with the same DSN. Its Cron Monitors
    /// wait for their first Check-in. Returns `false` if it was not pending deletion, or can no longer be restored.
    pub async fn restore(
        &self,
        project: &Project,
        member: &Member,
    ) -> Result<bool, storage::Error> {
        let (id, organisation, now) = (project.id, project.organisation_id, self.clock.now());
        let restore = move |main: &Transaction<'_>| {
            let restored = main.execute(
                "UPDATE projects
                SET deleted_at = NULL, deleted_by = NULL, deleted_by_name = NULL, purge_from = NULL
                WHERE id = ?1 AND purge_from > ?2",
                (id, now.as_millisecond()),
            )?;
            if restored == 0 {
                return Ok(None);
            }
            Ok::<_, storage::Error>(super::find(main, organisation, id)?)
        };
        let (closed, purges) = (self.closed.clone(), self.purges.clone());
        let follow = move |restored: &Option<Project>| {
            if let Some(project) = restored {
                let is = project.archived.as_ref().map(|_| Closed::Archived);
                closed.set(project, is);
                // So that it does not wake for nothing.
                purges.notify_one();
            }
        };
        let restored = self.storage.write_then(restore, follow).await?;
        if restored.is_some() {
            let by = &member.user.email;
            tracing::info!(project = id, by, "restored a Project");
        }
        Ok(restored.is_some())
    }
}

impl Projects {
    /// Ends the days in which `project`, which is pending deletion, could be restored, if `typed_name` is its name and
    /// `proof` is that of an Owner: it is purged now. Returns `false` if it was not pending deletion, or is being purged
    /// already.
    pub async fn purge_now(
        &self,
        project: &Project,
        typed_name: &str,
        proof: MemberProof,
    ) -> Result<bool, DeleteError> {
        let (id, now, typed_name) = (project.id, self.clock.now(), typed_name.trim().to_owned());
        let by_email = proof.member().user.email.clone();
        let end = move |main: &Transaction<'_>| {
            confirm(main, id, &typed_name, &proof)?;
            let ended = main.execute(
                "UPDATE projects SET purge_from = ?2 WHERE id = ?1 AND purge_from > ?2",
                (id, now.as_millisecond()),
            )?;
            Ok::<_, DeleteError>(ended == 1)
        };
        let purges = self.purges.clone();
        let wake = move |ended: &bool| {
            if *ended {
                purges.notify_one();
            }
        };
        let ended = self.storage.write_then(end, wake).await?;
        if ended {
            tracing::info!(project = id, by = by_email, "deleted a Project permanently");
        }
        Ok(ended)
    }
}

/// Checks in the transaction that makes the change that `typed_name` is the name of the Project with the id `id`, and that
/// `proof` is still that of an Owner.
fn confirm(
    main: &Transaction<'_>,
    id: i64,
    typed_name: &str,
    proof: &MemberProof,
) -> Result<(), DeleteError> {
    let name: Option<String> = main
        .query_row("SELECT name FROM projects WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    if name.as_deref() != Some(typed_name) {
        return Err(DeleteError::WrongName);
    }
    let holder = proof.holder(main)?;
    if holder.role() < Role::Owner {
        return Err(DeleteError::Forbidden);
    }
    Ok(())
}

/// The addresses of the Owners of `organisation`.
fn owners(main: &Transaction<'_>, organisation: i64) -> rusqlite::Result<Vec<String>> {
    let mut query = main.prepare_cached(
        "SELECT users.email FROM members JOIN users ON users.id = members.user_id
        WHERE members.organisation_id = ?1 AND members.role = 'owner' ORDER BY users.email",
    )?;
    let owners = query.query_map([organisation], |row| row.get(0))?;
    owners.collect()
}
