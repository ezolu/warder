//! What becomes of each run: every rule of ADR 0022 and ADR 0001, by moving the clock. Time starts on 1 January 2030 at
//! 00:00 UTC.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::support::{
    jobs::{End, Job, badge, check_in, crontab},
    sdk::{Sdk, check_in_envelope, create_project, event_id, open_until_it_shows},
};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const PRODUCTION: &str = "production";

/// The settings of a job that runs every hour, may start 5 minutes late and take 10.
fn hourly() -> Value {
    let mut config = crontab("0 * * * *");
    config["checkin_margin"] = 5.into();
    config["max_runtime"] = 10.into();
    config
}

fn interval(value: u32, unit: &str) -> Value {
    json!({ "schedule": { "type": "interval", "value": value, "unit": unit }, "checkin_margin": 5 })
}

fn id(number: usize) -> Value {
    json!({ "check_in_id": event_id(number) })
}

impl Job {
    /// Waits until that is what production shows.
    async fn shows(&mut self, next: &str, runs: &[&str]) {
        self.until(PRODUCTION, next, runs).await;
    }
}

const FIRST: &str = "00:00 | Succeeded | 00:00 | Not reported";

/// A job that ran at 00:00, when it was first expected.
async fn job(config: Value) -> Job {
    let mut job = Job::with(config).await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    job
}

#[tokio::test]
async fn a_new_cron_monitor_expects_nothing_until_its_first_check_in() {
    let mut job = Job::with(hourly()).await;
    job.pass(3 * HOUR + 20 * MINUTE);
    job.send("ok", json!({ "environment": "staging" })).await;
    let staging = "Extra | Succeeded | 03:20 | Not reported";
    job.until("staging", "04:00", &[staging]).await;
    job.pass(HOUR);
    let missed = "04:00 | Missed | Not started | –";
    job.until("staging", "05:00", &[missed, staging]).await;
    // Nor does an Environment, although the Cron Monitor is not new.
    job.send("ok", json!({})).await;
    job.shows("05:00", &["Extra | Succeeded | 04:20 | Not reported"])
        .await;
}

#[tokio::test]
async fn a_run_with_no_check_in_in_time_is_missed() {
    let mut job = job(hourly()).await;
    job.shows("01:00", &[FIRST]).await;
    job.pass(HOUR + 5 * MINUTE - 1);
    job.until_recorded().await;
    job.shows("01:00", &[FIRST]).await;
    job.pass(1);
    let missed = "01:00 | Missed | Not started | –";
    job.shows("02:00", &[missed, FIRST]).await;
    // Each one is.
    job.pass(HOUR);
    let again = "02:00 | Missed | Not started | –";
    job.shows("03:00", &[again, missed, FIRST]).await;
    let judged = ["ok 00:00:00", "missed 01:05:00", "missed 02:05:00"];
    assert_eq!(job.judgements(), judged);
}

#[tokio::test]
async fn a_run_that_starts_in_time_is_not_missed() {
    let mut job = job(hourly()).await;
    job.pass(HOUR + 5 * MINUTE - 1);
    job.send("in_progress", id(1)).await;
    let run = "01:00 | In progress | 01:04 | 0 s so far";
    job.shows("02:00", &[run, FIRST]).await;
    job.pass(MINUTE);
    job.send("ok", id(1)).await;
    let run = "01:00 | Succeeded | 01:04 | 1 min";
    job.shows("02:00", &[run, FIRST]).await;
    assert_eq!(job.judgements(), ["ok 00:00:00", "ok 01:05:59"]);
}

#[tokio::test]
async fn a_missed_run_that_then_starts_becomes_late_and_its_result_counts() {
    for (status, result) in [("ok", "Succeeded"), ("error", "Failed")] {
        let mut job = job(hourly()).await;
        job.pass(HOUR + 5 * MINUTE);
        let missed = "01:00 | Missed | Not started | –";
        job.shows("02:00", &[missed, FIRST]).await;
        job.pass(15 * MINUTE);
        job.send("in_progress", id(1)).await;
        let late = "01:00 | In progress Late | 01:20 | 0 s so far";
        job.shows("02:00", &[late, FIRST]).await;
        job.pass(3 * MINUTE);
        job.send(status, id(1)).await;
        let late = format!("01:00 | {result} Late | 01:20 | 3 min");
        job.shows("02:00", &[&late, FIRST]).await;
        let result = format!("{status} 01:23:00");
        assert_eq!(
            job.judgements(),
            ["ok 00:00:00", "missed 01:05:00", &result]
        );
    }
}

/// Its Check-in comes with the result, so the run was missed, although it had started in time.
#[tokio::test]
async fn a_missed_run_that_reports_only_its_result_is_the_one_from_when_it_started() {
    for config in [hourly(), interval(1, "hour")] {
        let mut job = job(config).await;
        job.pass(2 * HOUR + 10 * MINUTE);
        let missed = [
            "02:00 | Missed | Not started | –",
            "01:00 | Missed | Not started | –",
            FIRST,
        ];
        job.shows("03:00", &missed).await;
        // From 00:59:30 on, which is early, but not an extra run.
        let sent = json!({
            "duration": HOUR + 10 * MINUTE + 30, "monitor_config": { "max_runtime": 100 },
        });
        job.sdk.check_in(&check_in("ok", &sent)).await;
        let late = "01:00 | Succeeded Late | 00:59 | 1 h 10 min";
        job.shows("03:00", &[missed[0], late, FIRST]).await;
    }
}

#[tokio::test]
async fn a_run_over_its_time_limit_is_a_failure_from_that_moment_and_stays_one() {
    let mut job = job(hourly()).await;
    job.pass(HOUR);
    job.send("in_progress", id(1)).await;
    job.pass(10 * MINUTE - 1);
    let run = "01:00 | In progress | 01:00 | 9 min 59 s so far";
    job.until_recorded().await;
    job.shows("02:00", &[run, FIRST]).await;
    job.pass(1);
    let run = "01:00 | Took too long | 01:00 | 10 min so far";
    job.shows("02:00", &[run, FIRST]).await;
    job.pass(5 * MINUTE);
    job.send("ok", id(1)).await;
    let run = "01:00 | Took too long | 01:00 | 15 min";
    job.shows("02:00", &[run, FIRST]).await;
    let mut judged = vec!["ok 00:00:00", "too_long 01:10:00"];
    assert_eq!(job.judgements(), judged);

    // The job can also say it itself. Exactly its limit is not over it.
    job.send("ok", json!({ "duration": 600 })).await;
    job.send("ok", json!({ "duration": 601 })).await;
    let exactly = "Extra | Succeeded | 01:05 | 10 min";
    let over = "Extra | Took too long | 01:04 | 10 min 1 s";
    job.shows("02:00", &[exactly, over, run, FIRST]).await;
    judged.extend(["ok 01:15:00", "too_long 01:15:00"]);
    assert_eq!(job.judgements(), judged);
}

#[tokio::test]
async fn a_start_up_to_one_minute_early_counts_as_the_scheduled_run() {
    let mut early = job(hourly()).await;
    early.pass(HOUR - MINUTE);
    early.send("ok", json!({})).await;
    let run = "01:00 | Succeeded | 00:59 | Not reported";
    early.shows("02:00", &[run, FIRST]).await;

    let mut too_early = job(hourly()).await;
    too_early.pass(HOUR - MINUTE - 1);
    too_early.send("ok", json!({})).await;
    let run = "Extra | Succeeded | 00:58 | Not reported";
    too_early.shows("01:00", &[run, FIRST]).await;
}

#[tokio::test]
async fn a_start_counts_for_the_nearest_time_if_they_are_a_minute_apart() {
    let mut job = job(crontab("* * * * *")).await;
    job.pass(89);
    job.send("ok", json!({})).await;
    let first = "00:01 | Succeeded | 00:01 | Not reported";
    job.shows("00:02", &[first, FIRST]).await;
    job.pass(MINUTE + 2);
    job.send("ok", json!({})).await;
    // That was 31 seconds after 00:02, and 29 before 00:03, so the one at 00:02 can still start.
    let second = "00:03 | Succeeded | 00:02 | Not reported";
    job.shows("00:02", &[second, first, FIRST]).await;
    job.pass(29);
    let missed = "00:02 | Missed | Not started | –";
    job.shows("00:04", &[second, missed, first, FIRST]).await;
}

#[tokio::test]
async fn an_extra_run_counts_but_does_not_hide_the_next_scheduled_one() {
    let mut job = job(hourly()).await;
    job.pass(30 * MINUTE);
    job.send("error", json!({})).await;
    let extra = "Extra | Failed | 00:30 | Not reported";
    job.shows("01:00", &[extra, FIRST]).await;
    job.pass(35 * MINUTE);
    let missed = "01:00 | Missed | Not started | –";
    job.shows("02:00", &[missed, extra, FIRST]).await;

    // The next start takes the place of the one that was missed, and only that one does.
    job.pass(MINUTE);
    job.send("ok", json!({})).await;
    job.pass(MINUTE);
    job.send("ok", json!({})).await;
    let late = "01:00 | Succeeded Late | 01:06 | Not reported";
    let second = "Extra | Succeeded | 01:07 | Not reported";
    job.shows("02:00", &[second, late, extra, FIRST]).await;
    let judged = [
        "ok 00:00:00",
        "error 00:30:00",
        "missed 01:05:00",
        "ok 01:06:00",
        "ok 01:07:00",
    ];
    assert_eq!(job.judgements(), judged);
}

#[tokio::test]
async fn only_the_last_scheduled_run_can_still_start_once_it_was_missed() {
    let mut job = job(hourly()).await;
    job.pass(2 * HOUR + 6 * MINUTE);
    let first = "01:00 | Missed | Not started | –";
    let second = "02:00 | Missed | Not started | –";
    job.shows("03:00", &[second, first, FIRST]).await;
    for _ in 0..2 {
        job.send("ok", json!({})).await;
    }
    let late = "02:00 | Succeeded Late | 02:06 | Not reported";
    let extra = "Extra | Succeeded | 02:06 | Not reported";
    job.shows("03:00", &[extra, late, first, FIRST]).await;
    job.pass(HOUR - 2 * MINUTE);
    job.send("ok", json!({})).await;
    let third = "03:00 | Succeeded | 03:04 | Not reported";
    job.shows("04:00", &[third, extra, late, first, FIRST])
        .await;
}

#[tokio::test]
async fn overlapping_runs_are_each_recorded_and_judged() {
    let mut config = hourly();
    config["max_runtime"] = 90.into();
    let mut job = Job::with(config).await;
    for number in 1..=2 {
        job.send("in_progress", id(number)).await;
        job.until_recorded().await;
        job.pass(HOUR);
    }
    // Both were in progress for half an hour.
    let second = "01:00 | In progress | 01:00 | 1 h so far";
    let first = "00:00 | Took too long | 00:00 | 2 h so far";
    job.shows("02:00", &[second, first]).await;
    job.send("ok", id(2)).await;
    job.send("ok", id(1)).await;
    let second = "01:00 | Succeeded | 01:00 | 1 h";
    let first = "00:00 | Took too long | 00:00 | 2 h";
    job.shows("02:00", &[second, first]).await;
    assert_eq!(job.judgements(), ["too_long 01:30:00", "ok 02:00:00"]);
}

#[tokio::test]
async fn each_start_sets_when_the_next_run_of_an_interval_is_expected() {
    let mut job = job(interval(1, "hour")).await;
    // Neither early nor extra.
    job.pass(20 * MINUTE);
    job.send("ok", json!({})).await;
    let second = "00:20 | Succeeded | 00:20 | Not reported";
    job.shows("01:20", &[second, FIRST]).await;
    job.pass(HOUR + 4 * MINUTE);
    job.send("ok", json!({})).await;
    let third = "01:20 | Succeeded | 01:24 | Not reported";
    job.shows("02:24", &[third, second, FIRST]).await;

    job.pass(HOUR + 5 * MINUTE);
    let missed = "02:24 | Missed | Not started | –";
    job.shows("03:24", &[missed, third, second, FIRST]).await;
    // If it stays away, that goes on.
    job.pass(HOUR);
    let again = "03:24 | Missed | Not started | –";
    job.shows("04:24", &[again, missed, third, second, FIRST])
        .await;
    job.pass(MINUTE);
    job.send("ok", json!({})).await;
    let late = "03:24 | Succeeded Late | 03:30 | Not reported";
    job.shows("04:30", &[late, missed, third, second, FIRST])
        .await;
}

#[tokio::test]
async fn a_run_may_start_later_than_the_next_one_if_the_settings_say_so() {
    let mut config = crontab("*/10 * * * *");
    config["checkin_margin"] = 25.into();
    let mut job = job(config).await;
    job.pass(21 * MINUTE);
    // For the one at 00:20, and then for the one that is closest to being missed.
    job.send("ok", json!({})).await;
    let second = "00:20 | Succeeded | 00:21 | Not reported";
    job.shows("00:10", &[second, FIRST]).await;
    job.pass(MINUTE);
    job.send("ok", json!({})).await;
    let first = "00:10 | Succeeded | 00:22 | Not reported";
    job.shows("00:30", &[first, second, FIRST]).await;
    job.pass(MINUTE);
    job.send("ok", json!({})).await;
    let extra = "Extra | Succeeded | 00:23 | Not reported";
    job.shows("00:30", &[extra, first, second, FIRST]).await;
}

#[tokio::test]
async fn new_settings_count_for_every_environment_from_then_on() {
    let mut job = job(hourly()).await;
    job.send("ok", json!({ "environment": "staging" })).await;
    job.until("staging", "01:00", &[FIRST]).await;
    // It may start later now.
    job.pass(HOUR + 4 * MINUTE);
    let mut config = hourly();
    config["checkin_margin"] = 20.into();
    let sent = |status: &str, config: &Value| {
        check_in(
            status,
            &json!({ "environment": "staging", "monitor_config": config }),
        )
    };
    job.sdk.check_in(&sent("ok", &config)).await;
    let second = "01:00 | Succeeded | 01:04 | Not reported";
    job.until("staging", "02:00", &[second, FIRST]).await;
    job.pass(16 * MINUTE - 1);
    job.until_recorded().await;
    job.shows("01:00", &[FIRST]).await;
    job.pass(1);
    let missed = "01:00 | Missed | Not started | –";
    job.shows("02:00", &[missed, FIRST]).await;

    // This start already follows the schedule that it brings.
    job.pass(10 * MINUTE);
    config["schedule"]["value"] = "30 * * * *".into();
    job.sdk.check_in(&sent("ok", &config)).await;
    let third = "01:30 | Succeeded | 01:30 | Not reported";
    job.until("staging", "02:30", &[third, second, FIRST]).await;
    job.shows("02:30", &[missed, FIRST]).await;
    config["timezone"] = "Asia/Kolkata".into();
    job.sdk.check_in(&sent("ok", &config)).await;
    job.shows("02:00", &[missed, FIRST]).await;
}

#[tokio::test]
async fn one_timer_holds_the_next_deadline_of_all() {
    let job = job(hourly()).await;
    let start = job.server.clock.now();
    let at = |minutes: u64| start + Duration::from_secs(minutes * MINUTE);
    let timer = async |job: &Job, minutes| {
        let is_set = async {
            while job.server.clock.deadlines() != [at(minutes)] {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let is_set = tokio::time::timeout(Duration::from_secs(20), is_set).await;
        assert!(is_set.is_ok(), "{:?}", job.server.clock.deadlines());
    };
    timer(&job, 65).await;
    for number in 0..20 {
        let config = interval(100 - number, "minute");
        let mut sent = check_in("ok", &json!({ "monitor_config": config }));
        sent["monitor_slug"] = format!("job-{number}").into();
        job.sdk.check_in(&sent).await;
    }
    timer(&job, 65).await;
    // One that is earlier wakes it, and so does a limit.
    let mut sent = check_in("ok", &json!({ "monitor_config": interval(20, "minute") }));
    sent["monitor_slug"] = "soon".into();
    job.sdk.check_in(&sent).await;
    timer(&job, 25).await;
    job.send("in_progress", id(1)).await;
    timer(&job, 10).await;
    job.send("ok", id(1)).await;
    timer(&job, 25).await;
    job.pass(25 * MINUTE);
    timer(&job, 45).await;
}

#[tokio::test]
async fn no_run_is_missed_that_was_due_while_warder_was_down() {
    for end in [End::Stop, End::Crash] {
        let job = job(hourly()).await;
        job.pass(50 * MINUTE);
        // Those at 01:00, 02:00 and 03:00 may have started.
        let mut job = job.down(end, 2 * HOUR + 11 * MINUTE).await;
        job.shows("03:00", &[FIRST]).await;
        job.pass(4 * MINUTE);
        job.shows("04:00", &[FIRST]).await;
        // From then on, it is expected as before.
        job.pass(HOUR);
        let missed = "04:00 | Missed | Not started | –";
        job.shows("05:00", &[missed, FIRST]).await;
        assert_eq!(job.judgements(), ["ok 00:00:00", "missed 04:05:00"]);
    }
}

#[tokio::test]
async fn a_moment_of_downtime_holds_back_only_the_run_that_could_start_then() {
    for end in [End::Stop, End::Crash] {
        // At 00:50 it could not, and at 01:03 it could.
        for (minutes, is_missed) in [(50, true), (63, false)] {
            let job = job(hourly()).await;
            job.pass(minutes * MINUTE);
            let mut job = job.down(end, 10).await;
            job.pass((65 - minutes) * MINUTE);
            let missed = ["01:00 | Missed | Not started | –", FIRST];
            let runs = if is_missed { &missed[..] } else { &missed[1..] };
            job.shows("02:00", runs).await;
        }
    }
}

#[tokio::test]
async fn a_run_can_still_start_in_time_after_a_downtime_or_be_one_that_was_held_back() {
    let job = job(hourly()).await;
    job.pass(59 * MINUTE);
    let mut job = job.down(End::Stop, 2 * MINUTE).await;
    job.send("ok", json!({})).await;
    let second = "01:00 | Succeeded | 01:01 | Not reported";
    job.shows("02:00", &[second, FIRST]).await;

    // Its start was not heard, but its result is.
    job.pass(58 * MINUTE);
    let mut job = job.down(End::Stop, 7 * MINUTE).await;
    job.shows("03:00", &[second, FIRST]).await;
    job.send("ok", id(1)).await;
    let third = "02:00 | Succeeded | 02:06 | Not reported";
    job.shows("03:00", &[third, second, FIRST]).await;
}

#[tokio::test]
async fn an_interval_counts_from_the_end_of_a_downtime_in_which_it_was_due() {
    let job = job(interval(1, "hour")).await;
    job.pass(55 * MINUTE);
    let mut job = job.down(End::Crash, 15 * MINUTE).await;
    job.shows("02:10", &[FIRST]).await;
    job.pass(HOUR + 5 * MINUTE);
    let missed = "02:10 | Missed | Not started | –";
    job.shows("03:10", &[missed, FIRST]).await;
}

/// Its end may have come while nobody listened.
#[tokio::test]
async fn a_run_that_was_in_progress_during_a_downtime_is_not_blamed_for_having_no_end() {
    for end in [End::Stop, End::Crash] {
        let mut job = Job::with(hourly()).await;
        job.send("in_progress", id(1)).await;
        job.until_recorded().await;
        job.pass(5 * MINUTE);
        let mut job = job.down(end, MINUTE).await;
        let run = "00:00 | In progress | 00:00 | 6 min so far";
        job.shows("01:00", &[run]).await;
        job.pass(4 * MINUTE);
        let run = "00:00 | No result | 00:00 | Not reported";
        job.shows("01:00", &[run]).await;
        assert_eq!(job.judgements(), [""; 0]);
        // It was still in progress, so now it is known to have taken too long.
        job.pass(MINUTE);
        job.send("ok", id(1)).await;
        let run = "00:00 | Took too long | 00:00 | 11 min";
        job.shows("01:00", &[run]).await;
        assert_eq!(job.judgements(), ["too_long 00:11:00"]);
    }
}

/// Lets nothing more into the Backlog, as a full disk would.
const FULL: &str = "CREATE TRIGGER full BEFORE INSERT ON envelopes
    BEGIN SELECT raise(ABORT, 'refused by the test'); END";

/// Creates another Project with the same job, which ran now.
async fn other_project(job: &mut Job) -> Sdk {
    let other = Sdk::new(&create_project(&mut job.browser, "Other").await);
    let sent = check_in("ok", &json!({ "monitor_config": hourly() }));
    other.check_in(&sent).await;
    open_until_it_shows(&mut job.browser, OTHER, &badge("Succeeded")).await;
    other
}

const OTHER: &str = "/projects/2/cron-monitors";

#[tokio::test]
async fn no_run_of_a_project_is_missed_while_its_check_ins_could_not_be_saved() {
    for end in [None, Some(End::Stop)] {
        let mut job = job(hourly()).await;
        other_project(&mut job).await;
        job.pass(HOUR + 2 * MINUTE);
        let backlog = Connection::open(job.server.data_dir().join("backlog.sqlite3")).unwrap();
        backlog.execute_batch(FULL).unwrap();
        let sent = check_in_envelope(&check_in("ok", &json!({})));
        assert_eq!(job.sdk.send(&sent).await.status, 500);
        backlog.execute_batch("DROP TRIGGER full").unwrap();
        drop(backlog);
        job.pass(3 * MINUTE);
        job.shows("02:00", &[FIRST]).await;
        open_until_it_shows(&mut job.browser, OTHER, &badge("Missed")).await;
        if let Some(end) = end {
            job = job.down(end, MINUTE).await;
        }
        // That was only for a moment.
        job.pass(HOUR);
        let missed = "02:00 | Missed | Not started | –";
        job.shows("03:00", &[missed, FIRST]).await;
    }
}

/// SDKs send nothing for the minute that they are told to wait, which here goes on until the run can start.
#[tokio::test]
async fn no_run_is_missed_while_a_project_is_over_the_limit_for_check_ins() {
    let mut job = job(hourly()).await;
    other_project(&mut job).await;
    job.pass(HOUR - 90);
    // Nobody knows this slug, so they are ignored.
    let item = "{\"type\":\"check_in\"}\n{\"monitor_slug\":\"a\",\"status\":\"ok\"}\n";
    let many = format!("{{}}\n{}", item.repeat(1000));
    for status in [200, 200, 200, 429] {
        assert_eq!(job.sdk.send(&many).await.status, status);
    }
    job.pass(90 + 5 * MINUTE);
    job.shows("02:00", &[FIRST]).await;
    open_until_it_shows(&mut job.browser, OTHER, &badge("Missed")).await;
}

/// Lets no run be recorded. Those that are missed can be.
const REFUSE: &str = "CREATE TRIGGER refuse BEFORE INSERT ON runs WHEN new.timing <> 'missed'
    BEGIN SELECT raise(ABORT, 'refused by the test'); END";

#[tokio::test]
async fn a_check_in_that_waits_in_the_backlog_while_its_deadline_passes_is_in_time() {
    for end in [None, Some(End::Stop), Some(End::Crash)] {
        let mut job = job(hourly()).await;
        other_project(&mut job).await;
        let main = Connection::open(job.server.data_dir().join("warder.sqlite3")).unwrap();
        main.execute_batch(REFUSE).unwrap();
        job.pass(HOUR + MINUTE);
        job.send("in_progress", id(1)).await;
        job.until_processing_failed().await;
        job.pass(5 * MINUTE);
        job.until_processing_failed().await;
        open_until_it_shows(&mut job.browser, OTHER, &badge("Missed")).await;
        job.shows("01:00", &[FIRST]).await;
        main.execute_batch("DROP TRIGGER refuse").unwrap();
        drop(main);
        match end {
            None => job.pass(1),
            Some(end) => job = job.down(end, 1).await,
        }
        let second = "01:00 | In progress | 01:01 | 5 min 1 s so far";
        job.shows("02:00", &[second, FIRST]).await;
        assert_eq!(job.judgements(), ["ok 00:00:00"]);
    }
}

#[tokio::test]
async fn no_run_is_missed_because_its_check_in_was_set_aside() {
    let mut job = job(hourly()).await;
    let main = Connection::open(job.server.data_dir().join("warder.sqlite3")).unwrap();
    main.execute_batch(REFUSE).unwrap();
    job.pass(HOUR + MINUTE);
    job.send("ok", json!({})).await;
    for _ in 0..2 {
        job.until_processing_failed().await;
        job.pass(1);
    }
    job.pass(4 * MINUTE);
    job.shows("02:00", &[FIRST]).await;
}

#[tokio::test]
async fn a_request_that_is_still_arriving_when_the_deadline_passes_is_in_time() {
    let mut job = job(hourly()).await;
    other_project(&mut job).await;
    job.pass(HOUR + 5 * MINUTE - 10);
    let body = check_in_envelope(&check_in("in_progress", &id(1)));
    let (start, rest) = body.as_bytes().split_at(body.len() - 10);
    let given_up = job.server.clock.now() + Duration::from_secs(30);
    let mut arriving = job.sdk.stall("", start).await;
    job.until_waiting_for(given_up).await;
    job.pass(20);
    open_until_it_shows(&mut job.browser, OTHER, &badge("Missed")).await;
    job.shows("01:00", &[FIRST]).await;
    arriving.write_all(rest).await.unwrap();
    let second = "01:00 | In progress | 01:04 | 20 s so far";
    job.shows("02:00", &[second, FIRST]).await;

    // If it never gets there, the run is missed after all.
    let body = check_in_envelope(&check_in("ok", &json!({})));
    job.pass(HOUR - 20);
    let arriving = job.sdk.stall("", &body.as_bytes()[..20]).await;
    let given_up = job.server.clock.now() + Duration::from_secs(30);
    job.until_waiting_for(given_up).await;
    job.pass(20);
    job.until_recorded().await;
    drop(arriving);
    let missed = "02:00 | Missed | Not started | –";
    let second = "01:00 | Took too long | 01:04 | 1 h so far";
    job.shows("03:00", &[missed, second, FIRST]).await;
    let judged = ["ok 00:00:00", "too_long 01:14:50", "missed 02:05:00"];
    assert_eq!(job.judgements(), judged);
}

/// The two databases do not commit together.
#[tokio::test]
async fn each_judgement_is_made_once_and_in_order_if_check_ins_are_processed_again() {
    let mut job = job(hourly()).await;
    let backlog = Connection::open(job.server.data_dir().join("backlog.sqlite3")).unwrap();
    let keep = "CREATE TRIGGER keep BEFORE DELETE ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(keep).unwrap();
    job.pass(HOUR + 20 * MINUTE);
    job.send("ok", json!({})).await;
    let late = "01:00 | Succeeded Late | 01:20 | Not reported";
    job.shows("02:00", &[late, FIRST]).await;
    job.until_processing_failed().await;
    backlog.execute_batch("DROP TRIGGER keep").unwrap();
    job.pass(1);
    job.until_recorded().await;
    job.pass(45 * MINUTE);
    let missed = "02:00 | Missed | Not started | –";
    job.shows("03:00", &[missed, late, FIRST]).await;
    let judged = [
        "ok 00:00:00",
        "missed 01:05:00",
        "ok 01:20:00",
        "missed 02:05:00",
    ];
    assert_eq!(job.judgements(), judged);
}
