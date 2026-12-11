//! The searches that people saved, for everyone in their Organisation.

use rusqlite::{Row, Transaction, types::Type};

use super::{Logs, Search};
use crate::{
    people::{Organisation, name_problem},
    projects::{NameError, Project},
    storage,
};

/// How many there can be for the Logs of one Project, and how many for those of all.
const MOST: i64 = 100;

/// What is saved of a search.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub search: Search,
    /// The rest is as in the address of the page, and empty if it is not there.
    pub range: String,
    pub from: String,
    pub until: String,
    pub view: String,
    pub order: String,
}

#[derive(Clone, Debug)]
pub struct SavedSearch {
    pub id: i64,
    pub name: String,
    pub kept: Kept,
}

impl Logs {
    /// Those for the Logs of `project`, or of all Projects if it is `None`, by name.
    pub async fn saved(
        &self,
        organisation: &Organisation,
        project: Option<&Project>,
    ) -> Result<Vec<SavedSearch>, storage::Error> {
        let scope = (organisation.id, project.map(|project| project.id));
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, name, search, range, from_date, until_date, view, pattern_order
                FROM saved_searches WHERE organisation_id = ?1 AND project_id IS ?2
                ORDER BY name COLLATE NOCASE, id",
            )?;
            let saved = query.query_map(scope, saved)?;
            Ok(saved.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
    }

    /// Saves a search as `name`, which no other for the same Logs may have.
    pub async fn save(
        &self,
        organisation: &Organisation,
        project: Option<&Project>,
        name: &str,
        kept: Kept,
    ) -> Result<(), NameError> {
        let name = name.trim().to_owned();
        if let Some(problem) = name_problem(&name) {
            return Err(NameError::Problem(problem));
        }
        // It is opened as this text.
        if Search::parse(&kept.search.text()).as_ref() != Ok(&kept.search) {
            let problem = "This search is too long to be saved. Make it a little shorter.";
            return Err(NameError::Problem(problem));
        }
        let (organisation, project) = (organisation.id, project.map(|project| project.id));
        let now = self.clock.now().as_millisecond();
        let save = move |transaction: &Transaction<'_>| {
            let (count, is_taken) = transaction
                .query_row(
                    "SELECT count(*), ifnull(max(name = ?3), 0) FROM saved_searches
                    WHERE organisation_id = ?1 AND project_id IS ?2",
                    (organisation, project, &name),
                    |row| Ok((row.get::<_, i64>(0)?, row.get(1)?)),
                )
                .map_err(storage::Error::from)?;
            if is_taken {
                return Err(NameError::Problem("Another saved search has this name."));
            }
            if count >= MOST {
                let problem =
                    "There are 100 saved searches here, which is the most. Delete one first.";
                return Err(NameError::Problem(problem));
            }
            let search = serde_json::to_string(&kept.search).expect("its keys are text");
            let sql =
                "INSERT INTO saved_searches (organisation_id, project_id, name, search, range,
                    from_date, until_date, view, pattern_order, created_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";
            let values = (
                organisation,
                project,
                name,
                search,
                kept.range,
                kept.from,
                kept.until,
                kept.view,
                kept.order,
                now,
            );
            let saved = transaction.execute(sql, values);
            saved.map_err(storage::Error::from)?;
            Ok(())
        };
        self.storage.write(save).await
    }

    /// Deletes the one with the id `saved`. If it is not for these Logs, nothing changes.
    pub async fn delete_saved(
        &self,
        organisation: &Organisation,
        project: Option<&Project>,
        saved: i64,
    ) -> Result<(), storage::Error> {
        let values = (saved, organisation.id, project.map(|project| project.id));
        let delete = move |transaction: &Transaction<'_>| {
            let sql = "DELETE FROM saved_searches
                WHERE id = ?1 AND organisation_id = ?2 AND project_id IS ?3";
            transaction.execute(sql, values)?;
            Ok(())
        };
        self.storage.write(delete).await
    }
}

fn saved(row: &Row<'_>) -> rusqlite::Result<SavedSearch> {
    let search = serde_json::from_str(&row.get::<_, String>(2)?);
    let search = search
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(2, Type::Text, error.into()))?;
    Ok(SavedSearch {
        id: row.get(0)?,
        name: row.get(1)?,
        kept: Kept {
            search,
            range: row.get(3)?,
            from: row.get(4)?,
            until: row.get(5)?,
            view: row.get(6)?,
            order: row.get(7)?,
        },
    })
}
