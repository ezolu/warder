use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
};

use rusqlite::Transaction;

use crate::storage;

/// The active key of every Project in the installation, by the Project's id. Cloning it gives the
/// same one. Only the writer changes it, right after each commit, so changes come in the same order
/// as in the database.
#[derive(Clone)]
pub struct ActiveKeys(Arc<RwLock<HashMap<i64, ActiveKey>>>);

#[derive(Clone)]
pub struct ActiveKey {
    pub organisation_id: i64,
    pub public_key: String,
}

pub fn load(transaction: &Transaction<'_>) -> Result<ActiveKeys, storage::Error> {
    let sql = "SELECT project_id, organisation_id, public_key FROM project_keys
        WHERE revoked_at IS NULL";
    let mut query = transaction.prepare(sql)?;
    let keys = query.query_map([], |row| {
        let key = ActiveKey {
            organisation_id: row.get(1)?,
            public_key: row.get(2)?,
        };
        Ok((row.get(0)?, key))
    })?;
    let keys = keys.collect::<Result<_, _>>()?;
    Ok(ActiveKeys(Arc::new(RwLock::new(keys))))
}

impl ActiveKeys {
    pub fn organisation_of(&self, project: i64, public_key: &str) -> Option<i64> {
        let keys = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let key = keys.get(&project)?;
        (key.public_key == public_key).then_some(key.organisation_id)
    }

    pub fn has(&self, project: i64) -> bool {
        let keys = self.0.read().unwrap_or_else(PoisonError::into_inner);
        keys.contains_key(&project)
    }

    pub fn set(&self, project: i64, key: Option<ActiveKey>) {
        let mut keys = self.0.write().unwrap_or_else(PoisonError::into_inner);
        match key {
            Some(key) => keys.insert(project, key),
            None => keys.remove(&project),
        };
    }
}
