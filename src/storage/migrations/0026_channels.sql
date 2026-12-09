-- Where a Project's Notifications go. `connection` is JSON with the kind, the address and the secrets, so only what sends
-- may read it, and nothing of it may reach a page or the log.
--
-- The other columns are about the last test: its id, when it was sent, and what came of it, as JSON. `test_outcome` is NULL
-- while it is under way, and stays so if Warder stopped meanwhile. All three are NULL if this connection was never tested.
CREATE TABLE channels (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    name TEXT NOT NULL,
    connection TEXT NOT NULL,
    is_on INTEGER NOT NULL DEFAULT 1,
    test_id TEXT,
    tested_at INTEGER,
    test_outcome TEXT
) STRICT;

CREATE INDEX channels_of_project ON channels (project_id);
