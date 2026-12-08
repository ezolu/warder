//! Changes the files of Logs behind the server's back, so that reading them shows.

use std::time::Duration;

use rusqlite::Connection;

use super::{server::TestServer, soon};

/// Makes every query for the Logs in a file go on without finding one, for much longer than a test waits. It
/// does end, so that a test fails and does not hang.
pub fn make_endless(server: &TestServer, file: &str) {
    change(
        server,
        file,
        "ALTER TABLE logs RENAME TO kept;
        CREATE VIEW logs AS
            WITH RECURSIVE endless (id) AS (
                SELECT 1 UNION ALL SELECT id + 1 FROM endless WHERE id < 300000000
            )
            SELECT endless.id, severity, template, environment, release, trace_id, span_id, message,
                attributes
            FROM endless JOIN kept ON kept.id = -endless.id",
    );
}

pub fn mend(server: &TestServer, file: &str) {
    change(
        server,
        file,
        "DROP VIEW logs; ALTER TABLE kept RENAME TO logs",
    );
}

/// Returns once a query on the file is under way, which has to be an endless one. SQLite tells: what was written last
/// cannot move from the log of changes into the file while someone reads that as it was before.
pub async fn until_it_is_read(server: &TestServer, file: &str) {
    let file = Connection::open(server.data_dir().join("logs").join(file)).unwrap();
    file.busy_timeout(Duration::ZERO).unwrap();
    file.execute_batch("CREATE TABLE IF NOT EXISTS tries (try)")
        .unwrap();
    let is_read = || {
        file.execute("INSERT INTO tries VALUES (1)", []).unwrap();
        let checkpoint = "PRAGMA wal_checkpoint(TRUNCATE)";
        file.query_row(checkpoint, [], |row| row.get::<_, bool>(0))
            .unwrap()
    };
    soon(async {
        while !is_read() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

pub fn change(server: &TestServer, file: &str, sql: &str) {
    let file = Connection::open(server.data_dir().join("logs").join(file)).unwrap();
    file.execute_batch(sql).unwrap();
}
