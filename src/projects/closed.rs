//! Which Projects are archived (ADR 0012) or pending deletion (ADR 0013), and which Organisations are closed (ADR 0018).
//! Ingest and every page ask it from memory.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, PoisonError, RwLock},
};

use rusqlite::Transaction;

use super::{Project, Projects};
use crate::{people::Organisation, storage};

/// Why a Project takes no data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// It can still be read.
    Archived,
    /// Nobody can open it until an Owner restores it, also if it was archived before.
    PendingDeletion,
    /// Its Organisation is closed, whatever the Project is. Only ingest is told this, by [`Projects::why_closed`].
    Organisation,
}

/// The Closed Organisations of the installation. Cloning it gives the same one. Only the writer changes it, right after
/// each commit.
#[derive(Clone, Default)]
pub struct ClosedOrganisations(Arc<RwLock<HashSet<i64>>>);

impl ClosedOrganisations {
    fn load(transaction: &Transaction<'_>) -> Result<Self, storage::Error> {
        let sql = "SELECT id FROM organisations WHERE closed_at IS NOT NULL";
        let mut query = transaction.prepare(sql)?;
        let ids = query.query_map([], |row| row.get(0))?;
        let ids = ids.collect::<Result<_, _>>()?;
        Ok(Self(Arc::new(RwLock::new(ids))))
    }

    /// Whether the Organisation with the id `organisation` is closed. It is answered from memory, and changes there right
    /// after the commit.
    pub fn is_closed(&self, organisation: i64) -> bool {
        let ids = self.0.read().unwrap_or_else(PoisonError::into_inner);
        ids.contains(&organisation)
    }

    /// Notes whether `organisation` is closed now.
    pub(super) fn set(&self, organisation: i64, closed: bool) {
        let mut ids = self.0.write().unwrap_or_else(PoisonError::into_inner);
        match closed {
            true => ids.insert(organisation),
            false => ids.remove(&organisation),
        };
    }
}

/// The closed Projects of the installation, each with the id of its Organisation. Cloning it gives the same one. Only
/// the writer changes it, right after each commit.
#[derive(Clone)]
pub(super) struct ClosedIds {
    projects: Arc<RwLock<HashMap<i64, (i64, Closed)>>>,
    pub organisations: ClosedOrganisations,
}

impl ClosedIds {
    pub fn load(transaction: &Transaction<'_>) -> Result<Self, storage::Error> {
        let organisations = ClosedOrganisations::load(transaction)?;
        let sql = "SELECT id, organisation_id, deleted_at IS NOT NULL FROM projects
            WHERE archived_at IS NOT NULL OR deleted_at IS NOT NULL";
        let mut query = transaction.prepare(sql)?;
        let ids = query.query_map([], |row| {
            let closed = match row.get(2)? {
                true => Closed::PendingDeletion,
                false => Closed::Archived,
            };
            Ok((row.get(0)?, (row.get(1)?, closed)))
        })?;
        let ids = ids.collect::<Result<_, _>>()?;
        Ok(Self {
            projects: Arc::new(RwLock::new(ids)),
            organisations,
        })
    }

    fn get(&self, project: i64) -> Option<(i64, Closed)> {
        let ids = self.projects.read().unwrap_or_else(PoisonError::into_inner);
        ids.get(&project).copied()
    }

    /// Notes what `project` is now: `None` if it is active.
    pub fn set(&self, project: &Project, closed: Option<Closed>) {
        let mut ids = self
            .projects
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        match closed {
            Some(closed) => ids.insert(project.id, (project.organisation_id, closed)),
            None => ids.remove(&project.id),
        };
    }

    /// Forgets a Project that was purged.
    pub fn forget(&self, project: i64) {
        let mut ids = self
            .projects
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        ids.remove(&project);
    }
}

impl Projects {
    /// Whether the Project with the id `project` takes no data, and why. It is answered from memory, and changes there
    /// right after the commit.
    pub fn closed(&self, project: i64) -> Option<Closed> {
        self.closed.get(project).map(|(_, closed)| closed)
    }

    /// Whether the Project with the id `project`, of the Organisation with the id `organisation`, takes no data at all,
    /// and why: first because the Organisation is closed, and then because the Project is (ADR 0018). It is answered
    /// from memory.
    pub fn why_closed(&self, organisation: i64, project: i64) -> Option<Closed> {
        if self.closed.organisations.is_closed(organisation) {
            return Some(Closed::Organisation);
        }
        self.closed(project)
    }

    /// The Closed Organisations, as they are in memory.
    pub fn closed_organisations(&self) -> &ClosedOrganisations {
        &self.closed.organisations
    }

    /// The same, for a Project of `organisation`. Any other is not.
    pub fn closed_in(&self, organisation: &Organisation, project: i64) -> Option<Closed> {
        let found = self.closed.get(project);
        found.and_then(|(of, closed)| (of == organisation.id).then_some(closed))
    }
}
