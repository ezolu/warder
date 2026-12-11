-- How the last backups went, for the Operator. There is no row until one was tried, and a restore removes it.
CREATE TABLE backups (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    succeeded_at INTEGER,
    -- When one last failed and why, if that was after the last that succeeded.
    failed_at INTEGER,
    failure TEXT
) STRICT;
