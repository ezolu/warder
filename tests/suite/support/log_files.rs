//! Changes the files of Logs behind the server's back, so that reading them shows.

use rusqlite::Connection;

use super::server::TestServer;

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

pub fn change(server: &TestServer, file: &str, sql: &str) {
    let file = Connection::open(server.data_dir().join("logs").join(file)).unwrap();
    file.execute_batch(sql).unwrap();
}
