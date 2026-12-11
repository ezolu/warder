-- What left the Backlog while an update was under way, as it was. If the update fails, the version before takes it
-- over again with the backup that was taken first. It is emptied once no update is under way.
CREATE TABLE kept_while_updating (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    event_id BLOB,
    items BLOB NOT NULL,
    is_check_in INTEGER NOT NULL
) STRICT;
