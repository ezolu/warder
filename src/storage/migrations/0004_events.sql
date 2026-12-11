-- `first_seen_at` and `last_seen_at` are when its Events happened. AUTOINCREMENT, so that an old link
-- never opens another Issue.
CREATE TABLE issues (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    title TEXT NOT NULL,
    event_count INTEGER NOT NULL,
    first_seen_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL
) STRICT;

CREATE INDEX issues_by_last_seen ON issues (project_id, last_seen_at, id);

-- Which Issue an Event belongs to. `version` is that of the rules that made `hash`.
CREATE TABLE grouping_keys (
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    version INTEGER NOT NULL,
    hash BLOB NOT NULL,
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    PRIMARY KEY (project_id, version, hash)
) STRICT, WITHOUT ROWID;

CREATE INDEX grouping_keys_of_issue ON grouping_keys (issue_id);

-- `event_id` is the id the SDK gave it, and `payload` the path of its file in the data directory.
CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    event_id BLOB NOT NULL,
    happened_at INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    release TEXT,
    environment TEXT,
    trace_id BLOB,
    span_id BLOB,
    payload TEXT NOT NULL,
    UNIQUE (project_id, event_id)
) STRICT;

CREATE INDEX events_of_issue ON events (issue_id, happened_at, id);

-- `event` is the id of the row, not the one the SDK gave.
CREATE TABLE event_tags (
    event INTEGER NOT NULL REFERENCES events (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    PRIMARY KEY (event, key)
) STRICT, WITHOUT ROWID;
