-- How many Logs each Project has in each hour, by severity (ADR 0021). `kind` says what else they share:
--   0: nothing, so these are all of them. `name` is 0.
--   1: the Environment, 2: the Release, 3: the Log pattern, which `name` is the id of. Patterns that came
--      after the first 1,000 of a day have 0 there, and are counted together.
-- `hour_at` is when the hour starts. Each batch of Logs changes some rows of one hour, and they are few and
-- next to each other, so that little is written for it.
CREATE TABLE log_counts (
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    hour_at INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    name INTEGER NOT NULL,
    severity INTEGER NOT NULL,
    logs INTEGER NOT NULL,
    PRIMARY KEY (project_id, hour_at, kind, name, severity)
) STRICT, WITHOUT ROWID;

-- The names in them, once for each UTC day, so that they can go together with that day. `day_at` is when it
-- starts.
CREATE TABLE log_names (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    day_at INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    name TEXT NOT NULL,
    UNIQUE (project_id, day_at, kind, name)
) STRICT;

-- How far the batches in each file of Logs are counted: all up to the one with the number `batch`. The file
-- gives them their numbers.
CREATE TABLE counted_logs (
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    day_at INTEGER NOT NULL,
    batch INTEGER NOT NULL,
    PRIMARY KEY (project_id, day_at)
) STRICT, WITHOUT ROWID;
