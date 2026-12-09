//! What no page shows: that the list of Cron Monitors uses its indexes, and how long it takes with many.

use std::time::Duration;

use rusqlite::Transaction;
use tempfile::TempDir;

use super::{
    CronMonitors, Timeline,
    timeline::{ALL, EARLIER, ENVIRONMENTS, MONITOR_HAS_FAILURES, OUT_OF_THE_ORDINARY},
};
use crate::{
    ManualClock,
    projects::Project,
    storage::{Error, Storage},
};

const NOW: &str = "2030-01-03T00:00:00Z";

async fn open() -> (TempDir, Storage, Project) {
    let data_dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(NOW.parse().unwrap()).clock();
    let storage = Storage::open(data_dir.path(), &clock).unwrap();
    let add = |main: &Transaction<'_>| {
        let sql = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
            INSERT INTO projects (id, organisation_id, name, created_at) VALUES (1, 1, 'Shop', 0)";
        Ok::<_, Error>(main.execute_batch(sql)?)
    };
    storage.write(add).await.unwrap();
    let project = Project {
        id: 1,
        organisation_id: 1,
        name: "Shop".to_owned(),
        rate_limit: None,
        archived: None,
        deleted: None,
        purged_at: None,
    };
    (data_dir, storage, project)
}

#[tokio::test]
async fn every_query_of_a_timeline_has_an_index() {
    let (_data_dir, storage, _) = open().await;
    let check = |main: &Transaction<'_>| {
        let monitors =
            format!("SELECT id FROM cron_monitors WHERE id = ?1 AND {MONITOR_HAS_FAILURES}");
        let failures = "COVERING INDEX failures_by_time (cron_environment_id=? AND judged_at>?)";
        for (sql, index) in [
            (
                ALL,
                "COVERING INDEX runs_by_start (cron_environment_id=? AND started_at>?)",
            ),
            (
                OUT_OF_THE_ORDINARY,
                "COVERING INDEX runs_out_of_the_ordinary (cron_environment_id=? AND started_at>?)",
            ),
            (EARLIER, failures),
            (ENVIRONMENTS, failures),
            (&monitors, failures),
        ] {
            let mut query = main.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let values = (1..=query.parameter_count()).map(|_| 1);
            let steps = query.query_map(rusqlite::params_from_iter(values), |row| row.get(3))?;
            let plan = steps.collect::<Result<Vec<String>, _>>()?.join("\n");
            assert!(plan.contains(index), "{sql}\n{plan}");
            assert!(!plan.contains("SCAN"), "{sql}\n{plan}");
        }
        Ok::<_, Error>(())
    };
    storage.read(check).await.unwrap();
    storage.close().await;
}

/// 1,000 Cron Monitors with 5 Environments each. Those on the first page run every minute, and the others every hour.
#[tokio::test]
#[ignore = "it measures time, so it needs an optimised build"]
async fn the_list_stays_quick_with_many_cron_monitors_and_runs() {
    for (name, failing) in [
        ("1 run in 500 failed", "number % 500 = 7"),
        ("every run failed", "TRUE"),
    ] {
        let (data_dir, storage, project) = open().await;
        let end = NOW.parse().unwrap();
        let add = move |main: &Transaction<'_>| {
            let end = jiff::Timestamp::as_millisecond(end);
            Ok::<_, Error>(main.execute_batch(&format!(
                "WITH RECURSIVE numbers (number) AS (SELECT 0 UNION ALL SELECT number + 1 FROM numbers LIMIT 1000)
                INSERT INTO cron_monitors (id, organisation_id, project_id, slug, crontab, time_zone, may_start_late,
                    may_take, failures_to_open, successes_to_resolve, set_by_code, created_at)
                SELECT number + 1, 1, 1, format('job-%04d', number), '* * * * *', 'UTC', 1, 30, 1, 1, 0, 0 FROM numbers;

                WITH RECURSIVE numbers (number) AS (SELECT 0 UNION ALL SELECT number + 1 FROM numbers LIMIT 5)
                INSERT INTO cron_environments (organisation_id, cron_monitor_id, name, first_check_in_at)
                SELECT 1, cron_monitors.id, format('environment-%d', number), 0 FROM cron_monitors, numbers;

                WITH RECURSIVE numbers (number) AS (SELECT 1 UNION ALL SELECT number + 1 FROM numbers LIMIT 2880)
                INSERT INTO runs (organisation_id, cron_environment_id, started_at, due_at, ended_at, took, result)
                SELECT 1, cron_environments.id, {end} - number * 60000, {end} - number * 60000,
                    {end} - number * 60000 + 900, 900, iif({failing}, 'error', 'ok')
                FROM numbers, cron_environments WHERE cron_monitor_id <= 50 OR number % 60 = 0;

                INSERT INTO judgements (organisation_id, cron_environment_id, run_id, judgement, judged_at, place)
                SELECT 1, cron_environment_id, id, result, ended_at, iif(result = 'error', id, NULL)
                FROM runs ORDER BY ended_at;"
            ))?)
        };
        storage.write(add).await.unwrap();
        let size = data_dir.path().join("warder.sqlite3").metadata().unwrap();
        println!("{name}, {} MB", size.len() / 1024 / 1024);
        let cron_monitors = CronMonitors::new(storage.clone(), ManualClock::new(end).clock());
        let mut longest = Duration::ZERO;
        for (page, after, only_with_failures) in [
            ("the first page", "", false),
            ("the first page again", "", false),
            ("the second page", "job-0049", false),
            ("those with failures", "", true),
        ] {
            #[expect(clippy::disallowed_methods, reason = "it measures real time")]
            let started = std::time::Instant::now();
            let listing = cron_monitors.list(&project, after.to_owned(), only_with_failures);
            let listed = listing.await.unwrap();
            let took = started.elapsed();
            longest = longest.max(took);
            let lanes = listed.monitors.iter().flat_map(|it| &it.environments);
            let runs: i64 = lanes
                .map(|(_, lane): &(_, Timeline)| lane.counts().all())
                .sum();
            println!(
                "{page}: {runs} runs of {} Cron Monitors, {took:.2?}",
                listed.monitors.len()
            );
        }
        storage.close().await;
        assert!(longest < Duration::from_secs(1), "{longest:?}");
    }
}
