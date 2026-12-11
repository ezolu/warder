-- When the next run is expected in each Environment (ADR 0022), and `deadline_at`, when it is missed if it has not
-- started by then. Both are NULL while nothing is expected until the next Check-in. With a crontab, `next_at` is the
-- first of its times that is neither past its deadline nor has a run.
ALTER TABLE cron_environments ADD COLUMN next_at INTEGER;
ALTER TABLE cron_environments ADD COLUMN deadline_at INTEGER;

CREATE INDEX cron_environments_by_deadline ON cron_environments (deadline_at) WHERE deadline_at IS NOT NULL;

-- `due_at` is when a run was expected, and NULL for an extra one. `timing` is `scheduled`, `extra`, `missed` or `late`,
-- which is one that was missed and then started. One that is missed has no start, and its `started_at` is the same as
-- its `due_at`. `limit_at` is when a run that is in progress will have taken too long. Afterwards it is NULL, and
-- `is_too_long` says whether the run did, also if it then ends. If a run has no result, no limit and did not take too
-- long, its end may have been lost while Warder could not take Check-ins.
ALTER TABLE runs ADD COLUMN due_at INTEGER;
ALTER TABLE runs ADD COLUMN timing TEXT NOT NULL DEFAULT 'scheduled';
ALTER TABLE runs ADD COLUMN limit_at INTEGER;
ALTER TABLE runs ADD COLUMN is_too_long INTEGER NOT NULL DEFAULT 0;

CREATE INDEX runs_by_due ON runs (cron_environment_id, due_at) WHERE due_at IS NOT NULL;
CREATE INDEX runs_by_limit ON runs (limit_at) WHERE limit_at IS NOT NULL;
CREATE INDEX runs_by_limit_in_environment ON runs (cron_environment_id, limit_at) WHERE limit_at IS NOT NULL;
DROP INDEX runs_in_progress;
CREATE INDEX runs_without_result ON runs (cron_environment_id, started_at, id)
    WHERE result IS NULL AND timing <> 'missed';

-- What was found out about the runs, each once, in the order of the ids: `missed`, `too_long`, `ok` or `error`. A run
-- that is missed and then starts gets another. One that took too long does not, however it ends. `judged_at` is when it
-- became true, not when Warder got to it.
CREATE TABLE judgements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    cron_environment_id INTEGER NOT NULL REFERENCES cron_environments (id) ON DELETE CASCADE,
    run_id INTEGER NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
    judgement TEXT NOT NULL,
    judged_at INTEGER NOT NULL
) STRICT;

CREATE INDEX judgements_by_environment ON judgements (cron_environment_id, id);
CREATE INDEX judgements_by_run ON judgements (run_id);

-- Until when Warder is known to have taken Check-ins, in one row. It is set with whatever is judged or recorded, so an
-- idle server does not write it. Nothing became due between then and the moment at which Warder stopped or crashed.
CREATE TABLE listening (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    until_at INTEGER NOT NULL
) STRICT;

-- When Warder did not run.
CREATE TABLE downtimes (
    id INTEGER PRIMARY KEY,
    from_at INTEGER NOT NULL,
    until_at INTEGER NOT NULL
) STRICT;

-- When Check-ins of a Project were refused or lost, or its SDKs were told to wait.
CREATE TABLE refused_check_ins (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    from_at INTEGER NOT NULL,
    until_at INTEGER NOT NULL
) STRICT;

CREATE INDEX refused_check_ins_by_project ON refused_check_ins (project_id, until_at);
