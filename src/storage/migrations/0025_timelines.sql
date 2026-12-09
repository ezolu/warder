-- For the timelines in the list of Cron Monitors. The runs that were anything but on time and successful, with all that
-- says what became of them, so that a job that runs every minute costs no more to show than one that runs daily.
CREATE INDEX runs_out_of_the_ordinary ON runs (cron_environment_id, started_at, id, result, timing, is_too_long, limit_at)
    WHERE result IS NOT 'ok' OR timing <> 'scheduled' OR is_too_long = 1;

-- The failures of a time, whenever their runs started. SQLite reads `place` again for its condition, so it is there too.
CREATE INDEX failures_by_time ON judgements (cron_environment_id, judged_at, run_id, place) WHERE place IS NOT NULL;
