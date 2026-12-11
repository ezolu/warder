-- The searches for Logs that people saved, for the Logs of one Project, or of all if `project_id` is null.
-- `search` is what was typed once it was read, as JSON with a version. The rest is as in the address of the
-- page: how far back it goes, or the dates that it covers instead, and how the Logs are shown.
CREATE TABLE saved_searches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER REFERENCES projects (id),
    name TEXT NOT NULL,
    search TEXT NOT NULL,
    range TEXT NOT NULL,
    from_date TEXT NOT NULL,
    until_date TEXT NOT NULL,
    view TEXT NOT NULL,
    pattern_order TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX saved_searches_of_project ON saved_searches (organisation_id, project_id);
