-- What the Dashboard counts. All of it changes in the transaction that stores an Event.

-- Those of each hour of the clock, in UTC. `events` are those that happened in it, and `new_issues` the Issues whose
-- `first_seen_at` is in it.
CREATE TABLE event_hours (
    project_id INTEGER NOT NULL REFERENCES projects (id),
    hour_at INTEGER NOT NULL,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    events INTEGER NOT NULL,
    new_issues INTEGER NOT NULL,
    PRIMARY KEY (project_id, hour_at)
) STRICT, WITHOUT ROWID;

-- The remainder of a time before 1970 is negative.
INSERT INTO event_hours (project_id, hour_at, organisation_id, events, new_issues)
SELECT project_id, at - (at % 3600000 + 3600000) % 3600000 AS hour_at, organisation_id, sum(events), sum(new_issues)
FROM (
    SELECT project_id, organisation_id, happened_at AS at, 1 AS events, 0 AS new_issues FROM events
    UNION ALL
    SELECT project_id, organisation_id, first_seen_at, 0, 1 FROM issues
)
GROUP BY project_id, 2;

-- The Regressions of each Project. `arrived_at` is when the Event arrived that caused it.
CREATE TABLE regressions (
    project_id INTEGER NOT NULL REFERENCES projects (id),
    arrived_at INTEGER NOT NULL,
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    PRIMARY KEY (project_id, arrived_at, issue_id)
) STRICT, WITHOUT ROWID;

-- If the Event is deleted, when it was processed is as near as can be.
INSERT OR IGNORE INTO regressions (project_id, arrived_at, issue_id, organisation_id)
SELECT issues.project_id, coalesce(events.received_at, issue_history.happened_at), issues.id, issues.organisation_id
FROM issue_history
JOIN issues ON issues.id = issue_history.issue_id
LEFT JOIN events ON events.id = event
WHERE kind = 'regression';

-- The newest Issues. It must not be written for each Event, so `first_seen_at` is only set when it changes.
CREATE INDEX issues_by_first_seen ON issues (project_id, first_seen_at, id);

-- `first_seen_at` is now in this one too, for the lists of new Issues. It is written for each Event anyway.
DROP INDEX issues_by_last_seen;
CREATE INDEX issues_by_last_seen ON issues (project_id, state, last_seen_at, id, last_event, first_seen_at);
