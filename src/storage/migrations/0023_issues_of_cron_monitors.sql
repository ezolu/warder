-- How many runs in a row have failed or succeeded in each Environment, up to the last that was judged. One of them is
-- always 0.
ALTER TABLE cron_environments ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE cron_environments ADD COLUMN successes INTEGER NOT NULL DEFAULT 0;

-- The Issues that are about an Environment of a Cron Monitor, and not about Events. `cron_environment_id` is NULL once
-- that is deleted. `last_failure` is the last judgement that was a failure, as in `judgements`.
--
-- In `issues`, they have failures where the others have Events: in `event_count`, `hours`, `first_seen_at` and
-- `last_seen_at`. `first_event` and `last_event` are a `place` in `judgements`, and `left_at` is when it had been last
-- seen before the last failure.
CREATE TABLE cron_issues (
    issue_id INTEGER PRIMARY KEY REFERENCES issues (id),
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    cron_environment_id INTEGER UNIQUE REFERENCES cron_environments (id) ON DELETE SET NULL,
    last_failure TEXT NOT NULL
) STRICT;

-- The place of a failure among the Events: it takes the id that the next of them would have had. The pages of a list
-- tell by it what came since the first of them was opened. A success has none.
ALTER TABLE judgements ADD COLUMN place INTEGER;

CREATE INDEX failures_by_place ON judgements (cron_environment_id, place, judged_at) WHERE place IS NOT NULL;

-- The judgement that caused it, for the Issue of a Cron Monitor.
ALTER TABLE issue_history ADD COLUMN judgement TEXT;
