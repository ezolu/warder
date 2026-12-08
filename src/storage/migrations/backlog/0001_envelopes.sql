-- What was accepted and is not processed yet, in the order it came. AUTOINCREMENT, so that removing
-- an envelope never removes a later one that was given the same id.
CREATE TABLE envelopes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    event_id BLOB,
    items BLOB NOT NULL
) STRICT;
