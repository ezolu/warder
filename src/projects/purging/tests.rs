//! What no page can show: that the Purge knows every table with what a Project owns.

use std::collections::BTreeSet;

use rusqlite::Transaction;

use super::{ALSO_PURGED, OF_ISSUES, PARTS};
use crate::{
    ManualClock,
    storage::{self, Storage},
};

/// The tables of the main database that hold what a Project owns, as the schema says: those with a `project_id`, and
/// those that refer to one of these, by a reference or by a column named after it, such as `issue_id` or `event`.
pub(crate) async fn of_a_project() -> BTreeSet<String> {
    let data_dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap()).clock();
    let storage = Storage::open(data_dir.path(), &clock).unwrap();
    let read = |main: &Transaction<'_>| {
        let sql = "SELECT tables.name, columns.name, references_.\"table\"
            FROM pragma_table_list AS tables
            JOIN pragma_table_info(tables.name) AS columns
            LEFT JOIN pragma_foreign_key_list(tables.name) AS references_ ON references_.\"from\" = columns.name
            WHERE tables.schema = 'main' AND tables.type IN ('table', 'virtual') AND tables.name NOT LIKE 'sqlite_%'";
        let mut query = main.prepare(sql)?;
        let columns = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok::<_, storage::Error>(
            columns.collect::<Result<Vec<(String, String, Option<String>)>, _>>()?,
        )
    };
    let columns = storage.read(read).await.unwrap();
    storage.close().await;

    let mut found = BTreeSet::from(["projects".to_owned()]);
    loop {
        let more: Vec<String> = columns
            .iter()
            .filter(|(table, column, refers_to)| {
                let named = column.strip_suffix("_id").unwrap_or(column);
                !found.contains(table)
                    && (column == "project_id"
                        || refers_to.as_ref().is_some_and(|it| found.contains(it))
                        || found.contains(&format!("{named}s")))
            })
            .map(|(table, ..)| table.clone())
            .collect();
        if more.is_empty() {
            return found;
        }
        found.extend(more);
    }
}

#[tokio::test]
async fn every_table_with_what_a_project_owns_is_purged() {
    let purged: BTreeSet<String> = PARTS
        .iter()
        .chain(OF_ISSUES)
        .map(|(table, _)| *table)
        .chain(ALSO_PURGED)
        .map(str::to_owned)
        .collect();
    let mut of_a_project = of_a_project().await;
    // Its Events and Issues are found by these, so they go with the Issues. It has no column that says so.
    of_a_project.insert("event_index".to_owned());
    let left_out: Vec<_> = of_a_project.difference(&purged).collect();
    assert!(
        left_out.is_empty(),
        "the Purge leaves {left_out:?}: give it a place in `PARTS` or `OF_ISSUES`"
    );
    let unknown: Vec<_> = purged.difference(&of_a_project).collect();
    assert!(unknown.is_empty(), "no Project owns {unknown:?}");
}
