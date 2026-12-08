-- The Releases that Events of each Project came from. They are ordered by `epoch`, then `precedence`, then `id`
-- (ADR 0006), so nothing in a row may ever change, and no row may go before its Project does. `epoch` goes up when
-- the names change between SemVer and others. `precedence` is made of a SemVer so that bytes compare as versions do,
-- and is empty for any other name. `src/events/releases.rs` makes both.
CREATE TABLE releases (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    name TEXT NOT NULL,
    epoch INTEGER NOT NULL,
    precedence BLOB NOT NULL,
    UNIQUE (project_id, name)
) STRICT;

CREATE INDEX releases_in_order ON releases (project_id, epoch, precedence, id);

-- Until now they were among the names that the filters offer, in the order in which they were first seen.
INSERT INTO releases (organisation_id, project_id, name, epoch, precedence)
WITH named AS (
    SELECT id, organisation_id, project_id, name, semver_precedence(name) AS precedence
    FROM event_names WHERE kind = 'release'
), compared AS (
    SELECT *, (precedence = x'') <> lag(precedence = x'', 1, precedence = x'')
        OVER (PARTITION BY project_id ORDER BY id) AS is_switch
    FROM named
)
SELECT organisation_id, project_id, name, sum(is_switch) OVER (PARTITION BY project_id ORDER BY id), precedence
FROM compared ORDER BY id;

DELETE FROM event_names WHERE kind = 'release';

-- `revision` goes up with each change of what has become of an Issue, and with nothing else. `awaits_release` is 1 for
-- one that is open until a newer Release is seen. `fixed_in` is the id of the Release from which on an Event reopens
-- one that is resolved; without it, any Event does.
ALTER TABLE issues ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE issues ADD COLUMN awaits_release INTEGER NOT NULL DEFAULT 0;
ALTER TABLE issues ADD COLUMN fixed_in INTEGER;

CREATE INDEX issues_awaiting_release ON issues (project_id) WHERE awaits_release = 1;

-- What happened to each Issue. The writer adds the rows, so a higher `id` was committed later. `event` is the id of the
-- row of the Event that caused it, which may be deleted since. `release` is the id of the Release that it came from, or
-- that has the fix. `member_id` is who did it, if anyone did, and `member_name` their name then, for when they have left.
CREATE TABLE issue_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    kind TEXT NOT NULL,
    happened_at INTEGER NOT NULL,
    event INTEGER,
    release INTEGER,
    member_id INTEGER,
    member_name TEXT
) STRICT;

CREATE INDEX history_of_issue ON issue_history (issue_id, id);

INSERT INTO issue_history (organisation_id, issue_id, kind, happened_at, event, release)
SELECT issues.organisation_id, issues.id, 'new', issues.first_seen_at, first_event, releases.id
FROM issues
LEFT JOIN events ON events.id = first_event
LEFT JOIN releases ON releases.project_id = issues.project_id AND releases.name = events.release
ORDER BY first_event, issues.id;
