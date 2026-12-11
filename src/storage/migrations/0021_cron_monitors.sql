-- The Cron Monitors of each Project, with their settings (ADR 0022). The schedule is either `crontab`, or every
-- `interval` of `interval_unit`s. `may_start_late` and `may_take` are in minutes. `name` is NULL until someone gives it
-- one, and it is called by its slug. `set_by_code` adds up the settings that the last run sent: 1 the schedule, 2 the
-- time zone, 4 `may_start_late`, 8 `may_take`, 16 `failures_to_open`, 32 `successes_to_resolve`. AUTOINCREMENT, so that
-- an old link never opens another one.
CREATE TABLE cron_monitors (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    slug TEXT NOT NULL,
    name TEXT,
    created_at INTEGER NOT NULL,
    crontab TEXT,
    interval INTEGER,
    interval_unit TEXT,
    time_zone TEXT NOT NULL,
    may_start_late INTEGER NOT NULL,
    may_take INTEGER NOT NULL,
    failures_to_open INTEGER NOT NULL,
    successes_to_resolve INTEGER NOT NULL,
    set_by_code INTEGER NOT NULL,
    UNIQUE (project_id, slug),
    CHECK ((crontab IS NULL) <> (interval IS NULL) AND (interval IS NULL) = (interval_unit IS NULL))
) STRICT;

-- The Environments of each, from their first Check-in on.
CREATE TABLE cron_environments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    cron_monitor_id INTEGER NOT NULL REFERENCES cron_monitors (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    first_check_in_at INTEGER NOT NULL,
    UNIQUE (cron_monitor_id, name)
) STRICT;

-- The runs in each Environment. `check_in_id` is the id the SDK gave it, if it did. `result` is `ok` or `error`, and
-- NULL while the run is in progress. `ended_at` is when the result arrived. `took` is in milliseconds, and NULL if
-- nobody can tell: the job reported only a result. Then `started_at` is when that arrived. If such a job says how long
-- it took, it started that much earlier.
CREATE TABLE runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    cron_environment_id INTEGER NOT NULL REFERENCES cron_environments (id) ON DELETE CASCADE,
    check_in_id BLOB,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    result TEXT,
    took INTEGER,
    CHECK ((result IS NULL) = (ended_at IS NULL))
) STRICT;

CREATE INDEX runs_by_start ON runs (cron_environment_id, started_at, id);
CREATE INDEX runs_in_progress ON runs (cron_environment_id, started_at, id) WHERE result IS NULL;
CREATE UNIQUE INDEX runs_by_check_in_id ON runs (cron_environment_id, check_in_id) WHERE check_in_id IS NOT NULL;

-- How far the Check-ins of each Project are recorded: all up to those in the envelope with this id in the Backlog.
CREATE TABLE recorded_check_ins (
    project_id INTEGER PRIMARY KEY REFERENCES projects (id),
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    envelope INTEGER NOT NULL
) STRICT;
