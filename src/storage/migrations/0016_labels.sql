-- The Labels of each Organisation. `folded` is the name in small letters, so that no two differ only in those.
CREATE TABLE labels (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    name TEXT NOT NULL,
    folded TEXT NOT NULL,
    UNIQUE (organisation_id, folded)
) STRICT;

-- Which Issues have which Labels. The last four columns are those of the Issue, so that the Issues with a Label are in
-- an index in the order of the lists.
CREATE TABLE issue_labels (
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    label_id INTEGER NOT NULL REFERENCES labels (id),
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    state TEXT NOT NULL,
    last_seen_at INTEGER NOT NULL,
    last_event INTEGER NOT NULL,
    PRIMARY KEY (issue_id, label_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX issues_by_label ON issue_labels (label_id, project_id, state, last_seen_at, issue_id, last_event);

-- Keeps those columns as they are in `issues`, whatever changes them there.
CREATE TRIGGER labels_follow_issue AFTER UPDATE OF state, last_seen_at, last_event ON issues
BEGIN
    UPDATE issue_labels SET state = new.state, last_seen_at = new.last_seen_at, last_event = new.last_event
    WHERE issue_id = new.id;
END;

-- The name that a Label had when it was put on the Issue or taken off.
ALTER TABLE issue_history ADD COLUMN label TEXT;
