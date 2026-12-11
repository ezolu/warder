-- How often each envelope that still waits could not be processed. It is apart from them because SQLite
-- would write the whole envelope again.
CREATE TABLE tries (
    envelope INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL,
    failed INTEGER NOT NULL
) STRICT;

-- Envelopes that failed too often, in the order they were set aside, and why the last try did.
CREATE TABLE set_aside (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    event_id BLOB,
    items BLOB NOT NULL,
    set_aside_at INTEGER NOT NULL,
    reason TEXT NOT NULL
) STRICT;
