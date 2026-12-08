//! Projects, and the public keys in their DSNs.

mod active_keys;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, types::Type};

use self::active_keys::{ActiveKey, ActiveKeys};
use crate::{
    Clock,
    people::{Organisation, hex, name_problem},
    storage::{self, Storage},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: i64,
    pub organisation_id: i64,
    pub name: String,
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

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Projects {
    storage: Storage,
    clock: Clock,
    active_keys: ActiveKeys,
}

impl Projects {
    /// Reads the active keys into memory. There may be only one of these for a data directory,
    /// because the keys in memory follow only the changes made through it.
    pub async fn load(storage: Storage, clock: Clock) -> Result<Self, storage::Error> {
        let active_keys = storage.read(active_keys::load).await?;
        Ok(Self {
            storage,
            clock,
            active_keys,
        })
    }

    /// The id of the Organisation whose Project has the id `project` and the active key
    /// `public_key`, or `None` if there is no such Project or that is not its key.
    ///
    /// It is answered from memory. A key that was rotated or revoked is gone from there before
    /// the change is reported as done.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "for ingest, which is not there yet")
    )]
    pub fn organisation_of_key(&self, project: i64, public_key: &str) -> Option<i64> {
        self.active_keys.organisation_of(project, public_key)
    }

    /// Every Project of `organisation`, by name.
    pub async fn all(&self, organisation: &Organisation) -> Result<Vec<Project>, storage::Error> {
        let organisation = organisation.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, organisation_id, name FROM projects WHERE organisation_id = ?1
                ORDER BY name COLLATE NOCASE, id",
            )?;
            let projects = query.query_map([organisation], |row| {
                Ok(Project {
                    id: row.get(0)?,
                    organisation_id: row.get(1)?,
                    name: row.get(2)?,
                })
            })?;
            Ok(projects.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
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

fn timestamp(column: usize, stored: i64) -> rusqlite::Result<Timestamp> {
    Timestamp::from_millisecond(stored).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Integer, error.into())
    })
}

#[cfg(test)]
mod tests;
