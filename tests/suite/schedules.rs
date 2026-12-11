//! When the next run of a Cron Monitor is expected: time zones, the changes of their clocks, and rare days.

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::support::{
    browser::Browser,
    people::set_up,
    sdk::{Sdk, create_project, open_until_it_shows},
    server::TestServer,
};

/// What the page of a job says about its next run, after a start at each of the times in `cases`.
struct Case {
    started: &'static str,
    schedule: Value,
    time_zone: &'static str,
    next: &'static str,
}

fn case(started: &'static str, crontab: &str, time_zone: &'static str, next: &'static str) -> Case {
    let schedule = json!({ "type": "crontab", "value": crontab });
    Case {
        started,
        schedule,
        time_zone,
        next,
    }
}

async fn check(cases: &[Case]) {
    for (number, case) in cases.iter().enumerate() {
        let started: Timestamp = case.started.parse().unwrap();
        let server = TestServer::start_when(started.as_second() as f64).await;
        let (mut browser, _): (Browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        let config = json!({ "schedule": case.schedule, "timezone": case.time_zone });
        let start = json!({
            "monitor_slug": "backup", "status": "in_progress", "monitor_config": config,
        });
        sdk.check_in(&start).await;
        let page = "/projects/1/cron-monitors/1";
        let list = "/projects/1/cron-monitors";
        open_until_it_shows(&mut browser, list, "<b>backup</b>").await;
        let page = browser.open(page).await;
        let (_, next) = page.html.split_once("Next run expected ").unwrap();
        // Two dates in the text of a case: the one it starts at, and this.
        let next = next.split('<').next().unwrap();
        assert_eq!(
            next, case.next,
            "{number}: {} from {}",
            case.schedule, case.started
        );
    }
}

#[tokio::test]
async fn a_crontab_follows_its_time_zone() {
    check(&[
        case(
            "2030-01-01T00:00:00Z",
            "0 2 * * *",
            "UTC",
            "1 Jan 2030, 02:00 UTC",
        ),
        case(
            "2030-01-01T02:00:00Z",
            "0 2 * * *",
            "UTC",
            "2 Jan 2030, 02:00 UTC",
        ),
        case(
            "2030-01-01T00:00:00Z",
            "0 2 * * *",
            "Asia/Kolkata",
            "1 Jan 2030, 20:30 UTC",
        ),
        // It is still Monday there.
        case(
            "2030-01-01T01:00:00Z",
            "0 22 * * mon",
            "America/New_York",
            "1 Jan 2030, 03:00 UTC",
        ),
    ])
    .await;
}

/// London's clocks go from 01:00 to 02:00 on 31 March 2030, and from 02:00 back to 01:00 on 27 October. As cron does it,
/// a job with a fixed time runs once on each of these days: if its time is left out, right after the change, and if it
/// comes twice, the first time. One with a star for its minutes or hours goes by the time that really passes.
#[tokio::test]
async fn a_change_of_the_clock_neither_skips_nor_repeats_a_run_at_a_fixed_time() {
    let zone = "Europe/London";
    check(&[
        case(
            "2030-03-31T00:30:00Z",
            "30 1 * * *",
            zone,
            "31 Mar 2030, 01:00 UTC",
        ),
        case(
            "2030-03-31T01:00:00Z",
            "30 1 * * *",
            zone,
            "1 Apr 2030, 00:30 UTC",
        ),
        case(
            "2030-03-31T00:30:00Z",
            "0 2 * * *",
            zone,
            "31 Mar 2030, 01:00 UTC",
        ),
        case(
            "2030-10-27T00:00:00Z",
            "30 1 * * *",
            zone,
            "27 Oct 2030, 00:30 UTC",
        ),
        case(
            "2030-10-27T00:30:00Z",
            "30 1 * * *",
            zone,
            "28 Oct 2030, 01:30 UTC",
        ),
        case(
            "2030-10-27T00:45:00Z",
            "0 2 * * *",
            zone,
            "27 Oct 2030, 02:00 UTC",
        ),
        // Those with a star.
        case(
            "2030-03-31T00:45:00Z",
            "*/15 1 * * *",
            zone,
            "1 Apr 2030, 00:00 UTC",
        ),
        case(
            "2030-03-31T00:30:00Z",
            "30 * * * *",
            zone,
            "31 Mar 2030, 01:30 UTC",
        ),
        case(
            "2030-10-27T00:30:00Z",
            "30 * * * *",
            zone,
            "27 Oct 2030, 01:30 UTC",
        ),
        // Half an hour, on an island.
        case(
            "2030-10-05T15:00:00Z",
            "15 2 * * *",
            "Australia/Lord_Howe",
            "5 Oct 2030, 15:30 UTC",
        ),
    ])
    .await;
}

#[tokio::test]
async fn a_crontab_finds_its_day_however_rare_that_is() {
    let start = "2030-01-01T00:00:30Z";
    check(&[
        case(start, "0 0 29 2 *", "UTC", "29 Feb 2032, 00:00 UTC"),
        // There is none in 2100.
        case(
            "2096-03-01T00:00:00Z",
            "0 0 29 2 *",
            "UTC",
            "29 Feb 2104, 00:00 UTC",
        ),
        // With a star in one of the fields for days, both have to be true: it has to be a Sunday.
        case(start, "0 0 29 2 */7", "UTC", "29 Feb 2032, 00:00 UTC"),
        case(
            "2032-03-01T00:00:00Z",
            "0 0 29 2 */7",
            "UTC",
            "29 Feb 2060, 00:00 UTC",
        ),
        // Without one, either is enough. The 13th is a Sunday.
        case(start, "0 0 13 * fri", "UTC", "4 Jan 2030, 00:00 UTC"),
        case(
            "2030-01-11T12:00:00Z",
            "0 0 13 * fri",
            "UTC",
            "13 Jan 2030, 00:00 UTC",
        ),
        case(start, "0 0 * * 7", "UTC", "6 Jan 2030, 00:00 UTC"),
        case(start, "0 0 31 * *", "UTC", "31 Jan 2030, 00:00 UTC"),
        case(
            "2030-01-31T12:00:00Z",
            "0 0 31 * *",
            "UTC",
            "31 Mar 2030, 00:00 UTC",
        ),
        case(
            start,
            "20-40/10,5 9-17 * jun ?",
            "UTC",
            "1 Jun 2030, 09:05 UTC",
        ),
        case(start, "@hourly", "UTC", "1 Jan 2030, 01:00 UTC"),
        case(start, "@weekly", "UTC", "6 Jan 2030, 00:00 UTC"),
        case(start, "@monthly", "UTC", "1 Feb 2030, 00:00 UTC"),
        case(start, "@yearly", "UTC", "1 Jan 2031, 00:00 UTC"),
    ])
    .await;
}

#[tokio::test]
async fn an_interval_counts_from_the_last_start() {
    let interval = |started, value: i64, unit: &str, next| Case {
        started,
        schedule: json!({ "type": "interval", "value": value, "unit": unit }),
        time_zone: "Europe/London",
        next,
    };
    let start = "2030-01-31T10:07:00Z";
    check(&[
        interval(start, 15, "minute", "31 Jan 2030, 10:22 UTC"),
        interval(start, 2, "hour", "31 Jan 2030, 12:07 UTC"),
        interval(start, 1, "day", "1 Feb 2030, 10:07 UTC"),
        interval(start, 2, "week", "14 Feb 2030, 10:07 UTC"),
        interval(start, 1, "month", "28 Feb 2030, 10:07 UTC"),
        interval(start, 1, "year", "31 Jan 2031, 10:07 UTC"),
    ])
    .await;
}
