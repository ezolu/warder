//! What is left on disk of a Project, as no page can show it once the Project is purged.

use std::{collections::BTreeMap, fs, path::Path};

use rusqlite::{Connection, OpenFlags};

/// Every table with rows of the Project with the id `project`, and how many: those with its id, and those that refer to
/// one of these, however far. Its files are there as `events/p<id>`, with the number of payloads, and `logs/p<id>-d`, with
/// the number of files. Those of the Backlog start with `backlog:`, and the index of Events is `event_index`.
pub fn left_of(data_dir: &Path, project: i64) -> BTreeMap<String, i64> {
    let mut left = BTreeMap::new();
    let payloads = data_dir.join("events").join(format!("p{project}"));
    left.insert(format!("events/p{project}"), files_below(&payloads));
    let start = format!("p{project}-d");
    let logs = fs::read_dir(data_dir.join("logs")).into_iter().flatten();
    let logs = logs.filter(|file| {
        let name = file.as_ref().unwrap().file_name();
        name.to_string_lossy().starts_with(&start)
    });
    left.insert(format!("logs/{start}"), logs.count() as i64);

    let main = open(&data_dir.join("warder.sqlite3"));
    for (table, count) in rows_of(&main, project) {
        left.insert(table, count);
    }
    let sql = format!("SELECT count(*) FROM event_index WHERE event_index MATCH 'tags:p{project}'");
    let indexed = main.query_row(&sql, [], |row| row.get(0)).unwrap();
    left.insert("event_index".to_owned(), indexed);
    let backlog = open(&data_dir.join("backlog.sqlite3"));
    for (table, count) in rows_of(&backlog, project) {
        left.insert(format!("backlog:{table}"), count);
    }
    left.retain(|_, count| *count > 0);
    left
}

/// Every row in the main database that refers to one that is gone.
pub fn dangling(data_dir: &Path) -> Vec<String> {
    let main = open(&data_dir.join("warder.sqlite3"));
    let mut check = main.prepare("PRAGMA foreign_key_check").unwrap();
    let rows = check.query_map([], |row| {
        let (table, row_id, parent): (String, Option<i64>, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?);
        Ok(format!("{table} {row_id:?} refers to {parent}"))
    });
    rows.unwrap().collect::<Result<_, _>>().unwrap()
}

fn open(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn files_below(path: &Path) -> i64 {
    let Ok(entries) = fs::read_dir(path) else {
        return i64::from(path.is_file());
    };
    entries
        .map(|entry| files_below(&entry.unwrap().path()))
        .sum()
}

/// How many rows each table of `database` has of `project`.
fn rows_of(database: &Connection, project: i64) -> BTreeMap<String, i64> {
    let sql = "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite_%'";
    let mut query = database.prepare(sql).unwrap();
    let tables: Vec<String> = query
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut rows = BTreeMap::new();
    for table in &tables {
        if table == "projects" {
            let sql = "SELECT count(*) FROM projects WHERE id = ?1";
            rows.insert(table.clone(), count(database, sql, project));
            continue;
        }
        let Some(path) = path_to_project(database, table, 0) else {
            continue;
        };
        let mut sql = format!("SELECT count(*) FROM \"{table}\" AS t0");
        for (step, (from, parent, to)) in path.iter().enumerate() {
            let (child, joined) = (step, step + 1);
            sql += &format!(
                " JOIN \"{parent}\" AS t{joined} ON t{joined}.\"{to}\" = t{child}.\"{from}\""
            );
        }
        sql += &format!(" WHERE t{}.project_id = ?1", path.len());
        rows.insert(table.clone(), count(database, &sql, project));
    }
    rows
}

/// The references that lead from `table` to one with a `project_id`, each as the column, the table it refers to and the
/// column there. `None` if none do.
fn path_to_project(
    database: &Connection,
    table: &str,
    depth: usize,
) -> Option<Vec<(String, String, String)>> {
    let has_project = |table: &str| {
        let sql = "SELECT count(*) FROM pragma_table_info(?1) WHERE name = 'project_id'";
        database
            .query_row(sql, [table], |row| row.get::<_, i64>(0))
            .unwrap()
            > 0
    };
    if has_project(table) {
        return Some(Vec::new());
    }
    if depth > 4 {
        return None;
    }
    let sql =
        "SELECT \"from\", \"table\", coalesce(\"to\", 'rowid') FROM pragma_foreign_key_list(?1)";
    let mut query = database.prepare(sql).unwrap();
    let references: Vec<(String, String, String)> = query
        .query_map([table], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    references.into_iter().find_map(|reference| {
        let mut path = path_to_project(database, &reference.1, depth + 1)?;
        path.insert(0, reference);
        Some(path)
    })
}

fn count(database: &Connection, sql: &str, project: i64) -> i64 {
    database
        .query_row(sql, [project], |row| row.get(0))
        .unwrap()
}
