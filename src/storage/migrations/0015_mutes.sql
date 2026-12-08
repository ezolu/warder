-- How long each Issue that is muted stays so: until `until_at`, or until `events` of its Events arrive within
-- `window_seconds`. With none of these it is forever. A row goes when its Mute ends or another takes its place.
--
-- Events count if they arrived at `started_at` or later, and if their envelope has a higher id than `after_envelope`,
-- which was the last one in the Backlog then. `counted` is the sum of the counts in `mute_arrivals`.
CREATE TABLE mutes (
    issue_id INTEGER PRIMARY KEY REFERENCES issues (id),
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    until_at INTEGER,
    events INTEGER,
    window_seconds INTEGER,
    started_at INTEGER NOT NULL,
    after_envelope INTEGER NOT NULL,
    counted INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX mutes_by_end ON mutes (until_at) WHERE until_at IS NOT NULL;

-- When the Events arrived that count for a Mute until a volume, as far back as its window goes. It is apart from
-- `events` because those can be deleted before the window is over.
CREATE TABLE mute_arrivals (
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    arrived_at INTEGER NOT NULL,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    count INTEGER NOT NULL,
    PRIMARY KEY (issue_id, arrived_at)
) STRICT, WITHOUT ROWID;

-- Which Mute began or ended, as in `mutes`.
ALTER TABLE issue_history ADD COLUMN until_at INTEGER;
ALTER TABLE issue_history ADD COLUMN events INTEGER;
ALTER TABLE issue_history ADD COLUMN window_seconds INTEGER;
