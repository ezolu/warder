//! Projects, and the public keys in their DSNs.

mod active_keys;
mod archiving;
mod closed;
mod closing;
mod deleting;
mod purging;
mod rate_limits;

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};
use tokio::sync::Notify;

pub(crate) use self::purging::still_stored;
#[cfg(test)]
pub(crate) use self::purging::tests::of_a_project;
use self::{
    active_keys::{ActiveKey, ActiveKeys},
    closed::ClosedIds,
    rate_limits::RateLimits,
};
pub use self::{
    closed::{Closed, ClosedOrganisations},
    closing::Closing,
    deleting::{DeleteError, Deletion},
    purging::Purging,
    rate_limits::OverLimit,
};
use crate::{
    Clock,
    people::{Organisation, hex, name_problem},
    storage::{self, Storage, timestamp},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: i64,
    pub organisation_id: i64,
    pub name: String,
    /// The most Events it may send in a minute.
    pub rate_limit: Option<u32>,
    /// `None` while it is active. It stays while the Project is pending deletion, so that it returns as it was.
    pub archived: Option<Done>,
    /// `None` unless it is pending deletion.
    pub deleted: Option<Done>,
    /// When it is purged, if it is pending deletion: [`PENDING_FOR`] after it was deleted, or once an Owner deleted it
    /// permanently. From then on it cannot be restored.
    pub purged_at: Option<Timestamp>,
}

/// When a Project was archived or deleted, and by whom.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    pub at: Timestamp,
    /// The name that they have now, or had when they left.
    pub by: String,
    /// Whether they have left the Organisation.
    pub by_former: bool,
}

/// How long a deleted Project is pending deletion, during which an Owner can restore it (ADR 0013).
pub const PENDING_FOR: SignedDuration = SignedDuration::from_hours(7 * 24);

impl Project {
    /// Whether it is pending deletion and can still be restored at `now`.
    pub fn is_restorable(&self, now: Timestamp) -> bool {
        self.purged_at.is_some_and(|purged_at| purged_at > now)
    }
}

/// A public key of a Project. At most one at a time is active, and that one is in its DSN.
#[derive(Clone, Debug)]
pub struct Key {
    pub id: i64,
    pub public_key: String,
    pub created_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

pub enum NameError {
    /// What is wrong with the name, in words for the person who typed it.
    Problem(&'static str),
    Storage(storage::Error),
}

impl From<storage::Error> for NameError {
    fn from(error: storage::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for NameError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Projects {
    storage: Storage,
    clock: Clock,
    active_keys: ActiveKeys,
    rate_limits: RateLimits,
    closed: ClosedIds,
    /// Wakes [`Purging`] when a Purge may be due sooner.
    purges: Arc<Notify>,
}

/// What [`read_project`] reads, from `projects`.
const PROJECT: &str = "SELECT projects.id, projects.organisation_id, projects.name, rate_limit,
        archived_at, coalesce(archiver.name, archived_by_name), archiver.id IS NULL,
        deleted_at, coalesce(deleter.name, deleted_by_name), deleter.id IS NULL, purge_from
    FROM projects
    LEFT JOIN members AS archived_by ON archived_by.id = projects.archived_by
    LEFT JOIN users AS archiver ON archiver.id = archived_by.user_id
    LEFT JOIN members AS deleted_by ON deleted_by.id = projects.deleted_by
    LEFT JOIN users AS deleter ON deleter.id = deleted_by.user_id";

fn read_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let done = |first: usize| match row.get::<_, Option<i64>>(first)? {
        Some(at) => Ok(Some(Done {
            at: timestamp(first, at)?,
            by: row.get(first + 1)?,
            by_former: row.get(first + 2)?,
        })),
        None => Ok::<_, rusqlite::Error>(None),
    };
    Ok(Project {
        id: row.get(0)?,
        organisation_id: row.get(1)?,
        name: row.get(2)?,
        rate_limit: row.get(3)?,
        archived: done(4)?,
        deleted: done(7)?,
        purged_at: row
            .get::<_, Option<i64>>(10)?
            .map(|at| timestamp(10, at))
            .transpose()?,
    })
}

impl Projects {
    /// Reads the active keys and the Rate limits into memory. There may be only one of these for a
    /// data directory, because what is in memory follows only the changes made through it.
    pub async fn load(storage: Storage, clock: Clock) -> Result<Self, storage::Error> {
        let of_limits = clock.clone();
        let load = |transaction: &Transaction<'_>| {
            let rate_limits = RateLimits::load(transaction, of_limits)?;
            let closed = ClosedIds::load(transaction)?;
            Ok::<_, storage::Error>((active_keys::load(transaction)?, rate_limits, closed))
        };
        let (active_keys, rate_limits, closed) = storage.read(load).await?;
        Ok(Self {
            storage,
            clock,
            active_keys,
            rate_limits,
            closed,
            purges: Arc::default(),
        })
    }

    /// The id of the Organisation whose Project has the id `project` and the active key
    /// `public_key`, or `None` if there is no such Project or that is not its key.
    ///
    /// It is answered from memory. A key that was rotated or revoked is gone from there before
    /// the change is reported as done.
    pub fn organisation_of_key(&self, project: i64, public_key: &str) -> Option<i64> {
        self.active_keys.organisation_of(project, public_key)
    }

    /// Whether there is a Project with the id `project` and an active key. It is answered from memory.
    pub fn has_key(&self, project: i64) -> bool {
        self.active_keys.has(project)
    }

    /// Whether `project` may send another Event in this minute. It is answered from memory.
    pub fn check_rate_limit(&self, project: i64) -> Result<(), OverLimit> {
        self.rate_limits.take(project, 0)
    }

    /// The same, and if it may, the Event is counted.
    pub fn count_event(&self, project: i64) -> Result<(), OverLimit> {
        self.rate_limits.take(project, 1)
    }

    /// Every Project of `organisation` that is active, by name: neither archived nor pending deletion. Whatever shows more
    /// than one Project shows these.
    pub async fn all(&self, organisation: &Organisation) -> Result<Vec<Project>, storage::Error> {
        let mut all = self.every(organisation).await?;
        all.retain(|project| project.archived.is_none() && project.deleted.is_none());
        Ok(all)
    }

    /// Every Project of `organisation`, archived ones and those pending deletion too, by name.
    pub async fn every(&self, organisation: &Organisation) -> Result<Vec<Project>, storage::Error> {
        let organisation = organisation.id;
        let find = move |transaction: &Transaction<'_>| {
            let sql = format!(
                "{PROJECT} WHERE projects.organisation_id = ?1
                ORDER BY projects.name COLLATE NOCASE, projects.id"
            );
            let mut query = transaction.prepare_cached(&sql)?;
            let projects = query.query_map([organisation], read_project)?;
            Ok(projects.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
    }

    /// The Project of `organisation` with the id `id`, also if it is archived or pending deletion.
    pub async fn find(
        &self,
        organisation: &Organisation,
        id: i64,
    ) -> Result<Option<Project>, storage::Error> {
        let organisation = organisation.id;
        let read = move |transaction: &Transaction<'_>| Ok(find(transaction, organisation, id)?);
        self.storage.read(read).await
    }

    /// Creates a Project with an active key, and returns its id.
    pub async fn create(&self, organisation: &Organisation, name: &str) -> Result<i64, NameError> {
        let name = checked(name)?;
        let organisation_id = organisation.id;
        let now = self.clock.now().as_millisecond();
        let create = move |transaction: &Transaction<'_>| {
            transaction.execute(
                "INSERT INTO projects (organisation_id, name, created_at) VALUES (?1, ?2, ?3)",
                (organisation_id, &name, now),
            )?;
            let project = Project {
                id: transaction.last_insert_rowid(),
                organisation_id,
                name,
                rate_limit: None,
                archived: None,
                deleted: None,
                purged_at: None,
            };
            add_key(transaction, &project, now)?;
            let key = active_key(transaction, &project)?;
            Ok::<_, storage::Error>((project.id, key))
        };
        let active_keys = self.active_keys.clone();
        let hold = move |(project, key): &(i64, _)| active_keys.set(*project, Option::clone(key));
        let (project, _) = self.storage.write_then(create, hold).await?;
        Ok(project)
    }

    pub async fn rename(&self, project: &Project, name: &str) -> Result<(), NameError> {
        let name = checked(name)?;
        let id = project.id;
        let rename = move |transaction: &Transaction<'_>| {
            transaction.execute("UPDATE projects SET name = ?1 WHERE id = ?2", (name, id))?;
            Ok::<_, storage::Error>(())
        };
        Ok(self.storage.write(rename).await?)
    }

    /// Sets the most Events that the Project may send in a minute, or lifts the limit.
    pub async fn set_rate_limit(
        &self,
        project: &Project,
        limit: Option<u32>,
    ) -> Result<(), storage::Error> {
        let id = project.id;
        let set = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE projects SET rate_limit = ?1 WHERE id = ?2";
            transaction.execute(sql, (limit, id))?;
            Ok(())
        };
        let rate_limits = self.rate_limits.clone();
        let hold = move |(): &()| rate_limits.set(id, limit);
        self.storage.write_then(set, hold).await
    }

    /// Every key the Project has had, the newest first.
    pub async fn keys(&self, project: &Project) -> Result<Vec<Key>, storage::Error> {
        let project = project.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, public_key, created_at, revoked_at FROM project_keys
                WHERE project_id = ?1 ORDER BY id DESC",
            )?;
            let keys = query.query_map([project], |row| {
                Ok(Key {
                    id: row.get(0)?,
                    public_key: row.get(1)?,
                    created_at: timestamp(2, row.get(2)?)?,
                    revoked_at: row
                        .get::<_, Option<i64>>(3)?
                        .map(|stored| timestamp(3, stored))
                        .transpose()?,
                })
            })?;
            Ok(keys.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
    }

    /// Gives the Project a key, unless it has an active one.
    pub async fn create_key(&self, project: &Project) -> Result<(), storage::Error> {
        let now = self.clock.now().as_millisecond();
        self.change_keys(project, move |transaction, project| {
            if active_key(transaction, project)?.is_none() {
                add_key(transaction, project, now)?;
            }
            Ok(())
        })
        .await
    }

    /// Revokes the key with the id `key` and puts a new one in its place. If that key is not the
    /// Project's active one, nothing changes.
    pub async fn rotate_key(&self, project: &Project, key: i64) -> Result<(), storage::Error> {
        let now = self.clock.now().as_millisecond();
        self.change_keys(project, move |transaction, project| {
            if revoke(transaction, project, key, now)? {
                add_key(transaction, project, now)?;
            }
            Ok(())
        })
        .await
    }

    /// Revokes the key with the id `key`, which leaves the Project without one. If that key is not
    /// the Project's active one, nothing changes.
    pub async fn revoke_key(&self, project: &Project, key: i64) -> Result<(), storage::Error> {
        let now = self.clock.now().as_millisecond();
        self.change_keys(project, move |transaction, project| {
            revoke(transaction, project, key, now).map(drop)
        })
        .await
    }

    /// Makes `change` to the Project's keys, in the database and then in memory.
    async fn change_keys(
        &self,
        project: &Project,
        change: impl FnOnce(&Transaction<'_>, &Project) -> rusqlite::Result<()> + Send + 'static,
    ) -> Result<(), storage::Error> {
        let id = project.id;
        let project = project.clone();
        let change = move |transaction: &Transaction<'_>| {
            change(transaction, &project)?;
            Ok::<_, storage::Error>(active_key(transaction, &project)?)
        };
        let active_keys = self.active_keys.clone();
        let hold = move |key: &Option<ActiveKey>| active_keys.set(id, key.clone());
        self.storage.write_then(change, hold).await.map(drop)
    }
}

/// The Project of the Organisation with the id `organisation` with the id `id`, in whatever state.
fn find(
    transaction: &Transaction<'_>,
    organisation: i64,
    id: i64,
) -> rusqlite::Result<Option<Project>> {
    let sql = format!("{PROJECT} WHERE projects.id = ?1 AND projects.organisation_id = ?2");
    let mut query = transaction.prepare_cached(&sql)?;
    query.query_row([id, organisation], read_project).optional()
}

fn checked(name: &str) -> Result<String, NameError> {
    let name = name.trim();
    match name_problem(name) {
        Some(problem) => Err(NameError::Problem(problem)),
        None => Ok(name.to_owned()),
    }
}

fn active_key(
    transaction: &Transaction<'_>,
    project: &Project,
) -> rusqlite::Result<Option<ActiveKey>> {
    let sql = "SELECT organisation_id, public_key FROM project_keys
        WHERE project_id = ?1 AND revoked_at IS NULL";
    let found = transaction.query_row(sql, [project.id], |row| {
        Ok(ActiveKey {
            organisation_id: row.get(0)?,
            public_key: row.get(1)?,
        })
    });
    found.optional()
}

/// Adds a random key of 128 bits, as long as Sentry's own.
fn add_key(transaction: &Transaction<'_>, project: &Project, now: i64) -> rusqlite::Result<()> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the system has random bytes");
    transaction.execute(
        "INSERT INTO project_keys (organisation_id, project_id, public_key, created_at)
        VALUES (?1, ?2, ?3, ?4)",
        (project.organisation_id, project.id, hex(&bytes), now),
    )?;
    Ok(())
}

/// Whether the key was active until now.
fn revoke(
    transaction: &Transaction<'_>,
    project: &Project,
    key: i64,
    now: i64,
) -> rusqlite::Result<bool> {
    let revoked = transaction.execute(
        "UPDATE project_keys SET revoked_at = ?1
        WHERE id = ?2 AND project_id = ?3 AND revoked_at IS NULL",
        (now, key, project.id),
    )?;
    Ok(revoked == 1)
}

#[cfg(test)]
mod tests;
