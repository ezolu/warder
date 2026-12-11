-- What the lists of Issues show, filter and search. All of it changes in the transaction that stores an Event.

-- `events` gets AUTOINCREMENT, so that a later Event has a higher id, also after the last ones were deleted:
-- the pages of a list tell by it what came since the first of them was opened. `number` is how many Events its
-- Issue had with it, counting those that were deleted.
ALTER TABLE event_tags RENAME TO old_event_tags;
ALTER TABLE events RENAME TO old_events;
DROP INDEX events_of_issue;

CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    number INTEGER NOT NULL,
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

INSERT INTO events
SELECT id, organisation_id, project_id, issue_id, row_number() OVER (PARTITION BY issue_id ORDER BY id),
    event_id, happened_at, received_at, release, environment, trace_id, span_id, payload
FROM old_events ORDER BY id;

CREATE INDEX events_of_issue ON events (issue_id, happened_at, id);

CREATE TABLE event_tags (
    event INTEGER NOT NULL REFERENCES events (id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    PRIMARY KEY (event, key)
) STRICT, WITHOUT ROWID;

INSERT INTO event_tags SELECT event, key, value, organisation_id FROM old_event_tags ORDER BY event, key;

DROP TABLE old_event_tags;
DROP TABLE old_events;

-- `state` is `open`, `resolved` or `muted`. `first_event` and `last_event` are the ids of the Events that were
-- stored first and last, whenever they happened, and stay when those are deleted. `left_at` is when it had last been
-- seen when a new Event came after all others had been deleted. `hours` is the sparkline: the
-- number of Events in each of 24 hours, of which the last is that of `last_seen_at`, as 32 bits each with the
-- lowest byte first. It is in this row because that is written for each Event anyway.
ALTER TABLE issues ADD COLUMN state TEXT NOT NULL DEFAULT 'open';
ALTER TABLE issues ADD COLUMN first_event INTEGER NOT NULL DEFAULT 0;
ALTER TABLE issues ADD COLUMN last_event INTEGER NOT NULL DEFAULT 0;
ALTER TABLE issues ADD COLUMN left_at INTEGER;
-- The default is 96 bytes, which is none in each hour. Issues from before this start with it.
ALTER TABLE issues ADD COLUMN hours BLOB NOT NULL
    DEFAULT x'000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000';

UPDATE issues SET
    first_event = coalesce((SELECT min(id) FROM events WHERE issue_id = issues.id), 0),
    last_event = coalesce((SELECT max(id) FROM events WHERE issue_id = issues.id), 0);

-- Both lists read this one, each state of each Project by itself. `last_event` is only there to be read with it.
DROP INDEX issues_by_last_seen;
CREATE INDEX issues_by_last_seen ON issues (project_id, state, last_seen_at, id, last_event);

-- The Environments and Releases that Events came with, to offer them in a filter. `kind` is `environment` or
-- `release`. Those with a higher id are newer.
CREATE TABLE event_names (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    UNIQUE (project_id, kind, name)
) STRICT;

CREATE INDEX event_names_by_age ON event_names (project_id, kind, id);

INSERT INTO event_names (organisation_id, project_id, kind, name)
SELECT organisation_id, project_id, 'environment', environment FROM events
WHERE environment IS NOT NULL GROUP BY project_id, environment ORDER BY min(id);
INSERT INTO event_names (organisation_id, project_id, kind, name)
SELECT organisation_id, project_id, 'release', release FROM events
WHERE release IS NOT NULL GROUP BY project_id, release ORDER BY min(id);

-- The words and Tags of each Event. `rowid` is the id of the Issue times 2^32, plus the `number` of the Event,
-- so the Events of an Issue are next to each other and a search can skip the rest of them. Number 0 is the title
-- of the Issue, which can be found when its Events are gone. `src/events/index.rs` says what is in the columns.
-- It does not keep the text itself, but a row can be deleted by its `rowid`.
CREATE VIRTUAL TABLE event_index USING fts5 (
    words,
    tags,
    content = '',
    contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Events from before this are found by the title of their Issue only.
INSERT INTO event_index (rowid, words, tags)
SELECT id << 32, title, 'o' || organisation_id || ' p' || project_id || ' i' || id FROM issues ORDER BY id;
