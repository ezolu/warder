-- When the Purge of a Project that is pending deletion may begin (ADR 0013): seven days after it was deleted, or when an
-- Owner deleted it permanently. From then on it cannot be restored. NULL unless it is pending deletion.
ALTER TABLE projects ADD COLUMN purge_from INTEGER;

UPDATE projects SET purge_from = deleted_at + 7 * 24 * 60 * 60 * 1000 WHERE deleted_at IS NOT NULL;

CREATE INDEX projects_to_purge ON projects (purge_from) WHERE purge_from IS NOT NULL;

-- What stays of a Project once it is purged: its id, when it was deleted, and who did it, by the id of the Member and the
-- name that they had then. Not its name. `projects` gives no id twice, also once its row is gone.
CREATE TABLE purged_projects (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    deleted_at INTEGER NOT NULL,
    deleted_by INTEGER,
    deleted_by_name TEXT,
    purged_at INTEGER NOT NULL
) STRICT;

-- The Purge deletes Issues, and SQLite then looks for what refers to each.
CREATE INDEX regressions_of_issue ON regressions (issue_id);
CREATE INDEX alerted_issues_of_issue ON alerted_issues (issue_id);
