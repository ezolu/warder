-- AUTOINCREMENT, so that an id is never given twice, even once its row is gone: files are kept
-- under it.
CREATE TABLE projects (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX projects_of_organisation ON projects (organisation_id);

-- The public keys in DSNs. A revoked one stays.
CREATE TABLE project_keys (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    public_key TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    revoked_at INTEGER
) STRICT;

CREATE INDEX keys_of_project ON project_keys (project_id);
CREATE UNIQUE INDEX active_key_of_project ON project_keys (project_id) WHERE revoked_at IS NULL;
