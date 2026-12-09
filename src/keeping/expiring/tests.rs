//! What no page can show: that expiry knows of every table with what a Project owns, and finds what is due quickly.

use std::collections::BTreeSet;

use rusqlite::{Transaction, params};

use super::{EXPIRES, STAYS};
use crate::{
    ManualClock, cron_monitors, events, losses,
    projects::of_a_project,
    storage::{self, Storage},
    usage,
};

#[tokio::test]
async fn every_table_with_what_a_project_owns_expires_or_stays() {
    let expires: BTreeSet<_> = EXPIRES.into_iter().collect();
    let stays: BTreeSet<_> = STAYS.into_iter().collect();
    let both: Vec<_> = expires.intersection(&stays).collect();
    assert!(both.is_empty(), "{both:?} cannot both expire and stay");
    let mut of_a_project = of_a_project().await;
    // Its rows are those of Events and titles of Issues. It has no column that says so.
    of_a_project.insert("event_index".to_owned());
    let named: BTreeSet<String> = expires.union(&stays).map(|it| (*it).to_owned()).collect();
    let left_out: Vec<_> = of_a_project.difference(&named).collect();
    assert!(
        left_out.is_empty(),
        "say whether {left_out:?} expire: give each a place in `EXPIRES` or `STAYS`"
    );
    let unknown: Vec<_> = named.difference(&of_a_project).collect();
    assert!(unknown.is_empty(), "no Project owns {unknown:?}");
}

#[tokio::test]
async fn what_expires_is_found_by_an_index() {
    let data_dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap()).clock();
    let storage = Storage::open(data_dir.path(), &clock).unwrap();
    let check = |main: &Transaction<'_>| {
        let queries: [(&str, &str); 4] = [
            (events::expiry::EXPIRED, "INDEX events_by_arrival"),
            (cron_monitors::expiry::EXPIRED, "INDEX runs_by_start"),
            (losses::EXPIRED_DROPPED, "INDEX losses_by_period"),
            (usage::EXPIRED, "PRIMARY KEY"),
        ];
        for (sql, index) in queries {
            let mut query = main.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let steps = query.query_map(params![1, 5, 50], |row| row.get::<_, String>(3))?;
            let steps: Vec<_> = steps.collect::<Result<_, _>>()?;
            // No table is read from its start to its end.
            assert!(
                steps.iter().all(|step| !step.starts_with("SCAN")),
                "{sql}: {steps:?}"
            );
            assert!(
                steps.iter().any(|step| step.contains(index)),
                "{sql}: {steps:?}"
            );
        }
        Ok::<_, storage::Error>(())
    };
    storage.read(check).await.unwrap();
    storage.close().await;
}
