//! Cron Monitors, which Check-ins create, and the runs that they record.

use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support::{
    PATIENCE,
    browser::{Browser, Page},
    captures::{Step, apps},
    people::set_up,
    sdk::{Sdk, create_project, envelope, event_id, open_until_it_shows},
    server::TestServer,
    soon,
};

const LIST: &str = "/projects/1/cron-monitors";
const FIRST: &str = "/projects/1/cron-monitors/1";

#[tokio::test]
async fn the_check_ins_of_real_sdks_create_a_cron_monitor_with_the_settings_they_sent() {
    let mut count = 0;
    for app in apps().into_iter().filter(|app| app.sdk.check_ins) {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        let captures = app.captures();
        let check_ins = captures.iter().filter(|it| it.step == Step::CheckIns);
        for (request, result) in check_ins.zip(["In progress", "Succeeded"]) {
            assert_eq!(request.send(&sdk).await.status, 200, "{}", app.name);
            let list = open_until_it_shows(&mut browser, LIST, result).await;
            assert_eq!(list.link("<b>send-invoices</b>").unwrap(), FIRST);
            let page = browser.open(FIRST).await;
            page.shows("<h1>send-invoices</h1>");
            let took = match result {
                "Succeeded" => "1.5 s",
                _ => "0 s so far",
            };
            let runs = format!("Started Result Took 1 Jan 2030, 00:00 UTC {result} {took}");
            assert_eq!(
                page.section("Runs in staging").unwrap(),
                runs,
                "{}",
                app.name
            );
            assert_eq!(
                page.section("Settings").unwrap(),
                "Slug send-invoices \
                Schedule */5 * * * * Set by your code \
                Time zone Europe/London Set by your code \
                May start late by 2 min Set by your code \
                May take up to 10 min Set by your code \
                Opens an Issue after 1 failure \
                Resolves it after 1 success",
                "{}",
                app.name
            );
        }
        count += 1;
    }
    assert_eq!(count, 6);
}

const DAILY: &str = "@daily";

/// A Check-in of the job `backup`, with `more` in it.
fn check_in(status: &str, more: &Value) -> Value {
    let mut check_in = json!({ "monitor_slug": "backup", "status": status });
    let more = more.as_object().unwrap().clone();
    check_in.as_object_mut().unwrap().extend(more);
    check_in
}

fn crontab(value: &str) -> Value {
    json!({ "schedule": { "type": "crontab", "value": value } })
}

/// A Project with a job that runs daily, which has no run yet.
struct Job {
    server: TestServer,
    browser: Browser,
    sdk: Sdk,
    markers: usize,
}

impl Job {
    async fn new() -> Self {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        Self {
            server,
            browser,
            sdk,
            markers: 0,
        }
    }

    /// Sends a Check-in of the job, which also has its schedule.
    async fn send(&self, status: &str, more: Value) {
        let mut check_in = check_in(status, &more);
        check_in["monitor_config"] = crontab(DAILY);
        self.sdk.check_in(&check_in).await;
    }

    fn pass(&self, seconds: u64) {
        self.server.clock.advance(Duration::from_secs(seconds));
    }

    /// Returns once all Check-ins that were sent before are recorded, as those of one Project keep their order.
    async fn until_recorded(&mut self) {
        self.markers += 1;
        let slug = format!("marker-{}", self.markers);
        let marker = json!({
            "monitor_slug": slug, "status": "ok", "monitor_config": crontab(DAILY),
        });
        self.sdk.check_in(&marker).await;
        let name = format!("<b>{slug}</b>");
        open_until_it_shows(&mut self.browser, LIST, &name).await;
    }

    /// The page of the job, once all is recorded.
    async fn page(&mut self) -> Page {
        self.until_recorded().await;
        let list = self.browser.open(LIST).await;
        let link = list.link("<b>backup</b>").expect("it is in the list");
        self.browser.open(&link).await
    }

    /// Its runs in `production`, the last first, each with its time of day, its result and how long it took.
    async fn runs(&mut self) -> Vec<String> {
        runs(&self.page().await, "production")
    }
}

fn runs(page: &Page, environment: &str) -> Vec<String> {
    let runs = page.section(&format!("Runs in {environment}")).unwrap();
    let runs = runs.strip_prefix("Started Result Took ").unwrap();
    let runs = runs.split("1 Jan 2030, ").skip(1);
    runs.map(|run| run.trim().replace(" UTC", "")).collect()
}

#[tokio::test]
async fn settings_that_were_not_sent_have_their_defaults() {
    let mut job = Job::new().await;
    let schedule = json!({ "schedule": { "type": "interval", "value": 15, "unit": "minute" } });
    let sent = check_in("ok", &json!({ "monitor_config": schedule }));
    job.sdk.check_in(&sent).await;
    let page = job.page().await;
    assert_eq!(
        page.section("Settings").unwrap(),
        "Slug backup Schedule Every 15 minutes Set by your code May start late by 1 min \
        May take up to 30 min Opens an Issue after 1 failure Resolves it after 1 success"
    );
    let schedule = json!({ "schedule": { "type": "crontab", "value": "0 2 * * *" } });
    let sent = check_in("ok", &json!({ "monitor_config": schedule }));
    job.sdk.check_in(&sent).await;
    let settings = job.page().await.section("Settings").unwrap();
    let expected = "Slug backup Schedule 0 2 * * * Set by your code Time zone UTC May start";
    assert!(settings.starts_with(expected), "{settings}");
}

#[tokio::test]
async fn later_settings_update_it_and_unlock_once_a_run_starts_without_them() {
    let mut job = Job::new().await;
    job.send("in_progress", json!({ "check_in_id": event_id(1) }))
        .await;
    let config = json!({
        "schedule": { "type": "interval", "value": 1, "unit": "hour" },
        "timezone": "asia/karachi",
        "checkin_margin": 5,
        "max_runtime": 1500.0,
        "failure_issue_threshold": 3,
        "recovery_threshold": 2,
    });
    let end = json!({ "check_in_id": event_id(1), "monitor_config": config });
    job.sdk.check_in(&check_in("ok", &end)).await;
    let code = "Set by your code";
    assert_eq!(
        job.page().await.section("Settings").unwrap(),
        format!(
            "Slug backup Schedule Every hour {code} May start late by 5 min {code} \
            May take up to 1,500 min {code} Opens an Issue after 3 failures in a row {code} \
            Resolves it after 2 successes in a row {code}"
        )
    );

    // Only what this run sends is set by code from now on. The rest stays as it was.
    let start = json!({ "check_in_id": event_id(2), "monitor_config": crontab("5 4 * * mon") });
    job.sdk.check_in(&check_in("in_progress", &start)).await;
    let after = format!(
        "Slug backup Schedule 5 4 * * mon {code} Time zone Asia/Karachi May start late by 5 min \
        May take up to 1,500 min Opens an Issue after 3 failures in a row \
        Resolves it after 2 successes in a row"
    );
    assert_eq!(job.page().await.section("Settings").unwrap(), after);
    // Its end says nothing about them.
    let end = json!({ "check_in_id": event_id(2) });
    job.sdk.check_in(&check_in("ok", &end)).await;
    assert_eq!(job.page().await.section("Settings").unwrap(), after);
    job.sdk.check_in(&check_in("ok", &json!({}))).await;
    let unlocked = after.replace(&format!(" {code}"), "");
    assert_eq!(job.page().await.section("Settings").unwrap(), unlocked);
}

#[tokio::test]
async fn a_start_and_an_end_make_one_run_and_so_does_a_result_alone() {
    let mut job = Job::new().await;
    let id = |number| json!({ "check_in_id": event_id(number) });
    job.send("in_progress", id(1)).await;
    job.pass(200);
    assert_eq!(job.runs().await, ["00:00 In progress 3 min 20 s so far"]);
    job.send("error", id(1)).await;
    let failed = "00:00 Failed 3 min 20 s";
    assert_eq!(job.runs().await, [failed]);

    // What the job says about how long it took counts more.
    job.pass(3400);
    job.send("in_progress", id(2)).await;
    job.pass(60);
    let end = json!({ "check_in_id": event_id(2), "duration": 59.25 });
    job.send("ok", end).await;
    let second = "01:00 Succeeded 59.2 s";
    assert_eq!(job.runs().await, [second, failed]);

    // Whatever comes for a run that has ended changes nothing.
    for status in ["in_progress", "ok", "error"] {
        job.send(status, id(1)).await;
        job.send(status, id(2)).await;
    }
    assert_eq!(job.runs().await, [second, failed]);

    job.pass(3600);
    job.send(
        "ok",
        json!({ "check_in_id": event_id(3), "duration": 1800 }),
    )
    .await;
    job.send("error", id(4)).await;
    // The result of this one has overtaken its start.
    job.send("in_progress", id(3)).await;
    let alone = ["02:01 Failed Not reported", "01:31 Succeeded 30 min"];
    assert_eq!(job.runs().await, [alone[0], alone[1], second, failed]);
}

#[tokio::test]
async fn ids_have_dashes_or_not_and_zeros_are_the_latest_run_in_progress() {
    let mut job = Job::new().await;
    let plain = "0123456789abcdef0123456789abcdef";
    let dashed = "01234567-89AB-CDEF-0123-456789ABCDEF";
    job.send("in_progress", json!({ "check_in_id": plain }))
        .await;
    job.pass(60);
    job.send("ok", json!({ "check_in_id": dashed })).await;
    let first = "00:00 Succeeded 1 min";
    assert_eq!(job.runs().await, [first]);

    let zeros = [
        json!({ "check_in_id": "00000000-0000-0000-0000-000000000000" }),
        json!({ "check_in_id": event_id(0) }),
        // As PHP writes what is not set.
        json!({ "check_in_id": null }),
    ];
    job.send("in_progress", json!({ "check_in_id": event_id(7) }))
        .await;
    for id in &zeros[..2] {
        job.pass(60);
        job.send("in_progress", id.clone()).await;
    }
    // Each start is a run of its own, and each end is for the latest that still runs.
    job.pass(60);
    for (id, status) in zeros.iter().zip(["error", "ok", "error"]) {
        job.send(status, id.clone()).await;
    }
    let three = [
        "00:03 Failed 1 min",
        "00:02 Succeeded 2 min",
        "00:01 Failed 3 min",
    ];
    let before = [three[0], three[1], three[2], first];
    assert_eq!(job.runs().await, before);
    // None is left, so this is a run by itself.
    job.send("ok", zeros[0].clone()).await;
    let alone = "00:04 Succeeded Not reported";
    assert_eq!(job.runs().await[0], alone);
    assert_eq!(job.runs().await[1..], before);
}

#[tokio::test]
async fn each_environment_has_its_own_runs_from_its_first_check_in_on() {
    let mut job = Job::new().await;
    job.send("in_progress", json!({ "environment": "staging" }))
        .await;
    let page = job.page().await;
    assert_eq!(runs(&page, "staging"), ["00:00 In progress 0 s so far"]);
    assert_eq!(page.link("staging"), None);

    // The same id and no id at all are about runs of this one only.
    job.pass(60);
    job.send("error", json!({ "environment": "production" }))
        .await;
    for (environment, status) in [("staging", "in_progress"), ("production", "ok")] {
        let check_in = json!({ "environment": environment, "check_in_id": event_id(1) });
        job.send(status, check_in).await;
    }
    let page = job.page().await;
    let expected = ["00:01 Succeeded Not reported", "00:01 Failed Not reported"];
    assert_eq!(runs(&page, "production"), expected);
    let staging = job.browser.open(&page.link("staging").unwrap()).await;
    let expected = [
        "00:01 In progress 0 s so far",
        "00:00 In progress 1 min so far",
    ];
    assert_eq!(runs(&staging, "staging"), expected);

    let list = job.browser.open(LIST).await;
    let row = list.html.split("<b>backup</b>").nth(1).unwrap();
    let row = row.split("</ul>").next().unwrap();
    let production = row.find("production").unwrap();
    assert!(row.find("Succeeded").unwrap() > production);
    assert!(row.find("In progress").unwrap() > row.find("staging").unwrap());
    let none = format!("{FIRST}?environment=test");
    assert_eq!(job.browser.open(&none).await.status, 404);
}

#[tokio::test]
async fn an_unknown_slug_without_a_schedule_is_accepted_and_ignored() {
    let mut job = Job::new().await;
    let unusable = [
        json!(null),
        json!([]),
        json!({ "checkin_margin": 5 }),
        crontab("0 0 0 * * *"),
        json!({ "schedule": { "type": "interval", "value": 30, "unit": "second" } }),
        json!({ "schedule": { "type": "interval", "value": 0, "unit": "minute" } }),
        json!({ "schedule": { "type": "interval", "value": 1.5, "unit": "hour" } }),
        json!({ "schedule": { "type": "interval", "value": 11, "unit": "year" } }),
    ];
    for config in &unusable {
        let sent = check_in("ok", &json!({ "monitor_config": config }));
        job.sdk.check_in(&sent).await;
    }
    job.sdk.check_in(&check_in("ok", &json!({}))).await;
    job.until_recorded().await;
    let list = job.browser.open(LIST).await;
    assert!(!list.html.contains("backup"), "{}", list.html);

    // Once there is one, such settings cost it neither a run nor the settings it has.
    let config =
        json!({ "schedule": { "type": "crontab", "value": "5 4 * * *" }, "max_runtime": 7 });
    let sent = check_in("ok", &json!({ "monitor_config": config }));
    job.sdk.check_in(&sent).await;
    for config in &unusable {
        let mut config = config.clone();
        if config.is_object() {
            config["max_runtime"] = json!(-1);
            config["timezone"] = json!("Mars/Olympus");
        }
        let sent = check_in("ok", &json!({ "monitor_config": config }));
        job.sdk.check_in(&sent).await;
    }
    // These say nothing that Warder uses.
    for status in ["missed", "timeout", "unknown"] {
        job.send(status, json!({})).await;
    }
    let page = job.page().await;
    assert_eq!(runs(&page, "production").len(), 1 + unusable.len());
    let settings = page.section("Settings").unwrap();
    let expected = "Slug backup Schedule 5 4 * * * Time zone UTC May start late by 5 min \
        May take up to 7 min ";
    assert!(settings.starts_with(expected), "{settings}");
}

#[tokio::test]
async fn crontabs_are_read_as_cron_does() {
    let mut job = Job::new().await;
    let valid = [
        "* * * * *",
        "*/5 0-6,22-23 1,15 */2 1-5",
        "0 2 * * sun",
        "0 2 * JAN-mar,12 MON-FRI",
        "0 2 * * 7",
        "0 2 * * fri-sun",
        "5/15 2 ? * *",
        "0-59/10 2 * * ?",
        "0 0 29 2 *",
        "0 0 31 4,5 *",
        "0 0 31 4 1",
        "@hourly",
        "@midnight",
    ];
    let invalid = [
        "",
        "daily",
        "@reboot",
        "* * * *",
        "0 * * * * *",
        "60 * * * *",
        "* 24 * * *",
        "* * 0 * *",
        "* * 32 * *",
        "* * * 13 *",
        "* * * * 8",
        "*/0 * * * *",
        "+5 * * * *",
        "-5 * * * *",
        "9-5 * * * *",
        "5, * * * *",
        "1-2-3 * * * *",
        "mon * * * *",
        "? * * * *",
        "0 0 30 2 *",
        "0 0 31 4,6 *",
        "99999999999 * * * *",
    ];
    for crontabs in [&valid[..], &invalid[..]] {
        for (number, value) in crontabs.iter().enumerate() {
            let kind = if crontabs.len() == valid.len() {
                "good"
            } else {
                "bad"
            };
            let sent = json!({
                "monitor_slug": format!("{kind}-{number:02}"), "status": "ok", "monitor_config": crontab(value),
            });
            job.sdk.check_in(&sent).await;
        }
    }
    let spaces = json!({ "monitor_config": crontab("  0\t2  * * * ") });
    job.sdk.check_in(&check_in("ok", &spaces)).await;
    job.until_recorded().await;
    let list = job.browser.open(LIST).await;
    for (number, value) in valid.iter().enumerate() {
        let (_, row) = list
            .html
            .split_once(&format!("<b>good-{number:02}</b>"))
            .unwrap();
        let shown = format!("</a>\n<p class=\"help\">{value}, UTC</p>");
        assert!(row.starts_with(&shown), "{value}: {row}");
    }
    for (number, value) in invalid.iter().enumerate() {
        let name = format!("bad-{number:02}");
        assert!(!list.html.contains(&name), "{value}");
    }
    list.shows(">0 2 * * *, UTC<");
}

#[tokio::test]
async fn a_check_in_that_cannot_be_read_is_refused_alone_and_counted() {
    let mut job = Job::new().await;
    let large = "a".repeat(100 * 1024);
    for (status, what) in [
        (400, "nonsense".to_owned()),
        (400, "[]".to_owned()),
        (400, json!({ "status": "ok" }).to_string()),
        (
            400,
            json!({ "monitor_slug": " ", "status": "ok" }).to_string(),
        ),
        (400, json!({ "monitor_slug": "backup" }).to_string()),
        (
            400,
            check_in("ok", &json!({ "check_in_id": "7" })).to_string(),
        ),
        (
            400,
            check_in("ok", &json!({ "check_in_id": 7 })).to_string(),
        ),
        (413, check_in("ok", &json!({ "extra": large })).to_string()),
    ] {
        let mut good = check_in("ok", &json!({}));
        good["monitor_config"] = crontab(DAILY);
        let good = format!("{{\"type\":\"check_in\"}}\n{good}\n");
        for length in [String::new(), format!(",\"length\":{}", what.len())] {
            let bad = format!("{{\"type\":\"check_in\"{length}}}\n{what}\n");
            let answer = job.sdk.send(format!("{{}}\n{bad}{good}")).await;
            assert_eq!(answer.status, status, "{what:.100}");
            assert!(
                answer
                    .header("x-sentry-error")
                    .unwrap()
                    .contains("Check-in")
            );
        }
    }
    assert_eq!(job.runs().await.len(), 16);
    job.pass(10);
    let line = "14 Check-ins that could not be read, 2 Check-ins too large.";
    open_until_it_shows(&mut job.browser, LIST, line).await;
}

#[tokio::test]
async fn a_rate_limit_does_not_count_for_check_ins_and_3000_a_minute_do() {
    let mut job = Job::new().await;
    let settings = job.browser.open("/projects/1/settings").await;
    let limit = [("rate_limit", "1")];
    job.browser.submit(&settings, "Save limit", &limit).await;
    let other = Sdk::new(&create_project(&mut job.browser, "Other").await);
    let event = |number| envelope(&event_id(number), &json!({ "message": "It broke" }));
    assert_eq!(job.sdk.send(event(1)).await.status, 200);

    // Those in one envelope count one by one.
    let check_in = check_in("ok", &json!({ "monitor_config": crontab(DAILY) }));
    let many = |count| {
        let item = format!("{{\"type\":\"check_in\"}}\n{check_in}\n");
        format!("{{}}\n{}", item.repeat(count))
    };
    for _ in 0..29 {
        assert_eq!(job.sdk.send(many(100)).await.status, 200);
    }
    // Events are refused by now, and Check-ins are not.
    let (_, items) = event(2)
        .split_once('\n')
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .unwrap();
    let both = job.sdk.send(format!("{}{items}", many(99))).await;
    assert_eq!(both.status, 429);
    let limits = both.header("x-sentry-rate-limits").unwrap();
    assert!(
        limits.starts_with("60:error:project:rate_limit,86400:"),
        "{limits}"
    );
    job.pass(50);
    job.sdk.check_in(&check_in).await;

    // From the first that is too many, it is a minute.
    for (wait, seconds) in [(0, "60"), (30, "30"), (29, "1")] {
        job.pass(wait);
        let refused = job.sdk.send(many(2)).await;
        assert_eq!(refused.status, 429);
        let limits = refused.header("x-sentry-rate-limits").unwrap();
        let expected = format!("{seconds}:monitor:project:check_in_limit,86400:transaction;");
        assert!(limits.starts_with(&expected), "{limits}");
        assert_eq!(refused.header("retry-after"), Some(seconds));
        other.check_in(&check_in).await;
    }
    assert_eq!(job.sdk.send(event(3)).await.status, 200);
    job.pass(1);
    job.sdk.check_in(&check_in).await;
    job.pass(10);
    let line = "6 Check-ins over the limit of 3,000 a minute";
    open_until_it_shows(&mut job.browser, LIST, line).await;

    // Every one that was taken is there, 50 on a page.
    let mut page = job.page().await;
    let mut count = runs(&page, "production").len();
    while let Some(older) = page.link("Older runs") {
        assert_eq!(runs(&page, "production").len(), 50);
        page = job.browser.open(&older).await;
        count += runs(&page, "production").len();
    }
    assert_eq!(count, 3001);
}

/// Time stands still, so nothing that failed is tried again.
#[tokio::test]
async fn events_that_cannot_be_processed_do_not_hold_up_check_ins() {
    let mut job = Job::new().await;
    let main = Connection::open(job.server.data_dir().join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON issues
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    for number in 1..4 {
        job.sdk
            .capture(&event_id(number), &json!({ "message": "Bad" }))
            .await;
        job.send("ok", json!({})).await;
        assert_eq!(job.runs().await.len(), number);
    }
    let again = async |job: &Job| {
        let again = job.server.clock.now() + Duration::from_secs(1);
        while !job.server.clock.deadlines().contains(&again) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(again(&job)).await;
    main.execute_batch("DROP TRIGGER refuse").unwrap();

    // The other way round, too.
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON runs
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    job.send("ok", json!({})).await;
    job.pass(1);
    open_until_it_shows(&mut job.browser, "/projects/1/issues", "3 Events").await;
    soon(again(&job)).await;
    main.execute_batch("DROP TRIGGER refuse").unwrap();
    job.pass(1);
    assert_eq!(job.runs().await.len(), 4);
}

/// Both wait when the server starts, and a trigger sees what is stored first.
#[tokio::test]
async fn check_ins_are_processed_ahead_of_events_that_came_before_them() {
    let Job {
        server,
        browser,
        sdk,
        ..
    } = Job::new().await;
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON cron_monitors
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    server.break_disk();
    for number in 0..100 {
        sdk.capture(&event_id(number), &json!({ "message": "It broke" }))
            .await;
    }
    let sent = check_in("ok", &json!({ "monitor_config": crontab(DAILY) }));
    sdk.check_in(&sent).await;
    server.mend_disk();
    let stopped = server.stop().await;
    let watch = "DROP TRIGGER refuse;
        CREATE TABLE seen (events INTEGER);
        CREATE TRIGGER see AFTER INSERT ON runs
        BEGIN INSERT INTO seen SELECT count(*) FROM events; END";
    main.execute_batch(watch).unwrap();

    let server = stopped.start().await;
    let mut browser = browser.on(&server);
    open_until_it_shows(&mut browser, LIST, "Succeeded").await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "100 Events").await;
    let mut seen = main.prepare("SELECT events FROM seen").unwrap();
    let seen = seen.query_map([], |row| row.get(0)).unwrap();
    let seen: Vec<i64> = seen.collect::<Result<_, _>>().unwrap();
    assert_eq!(seen, [0]);
}

/// The two databases do not commit together. Without an id, only the Backlog can tell that it was recorded.
#[tokio::test]
async fn a_check_in_that_is_processed_again_is_recorded_once() {
    let mut job = Job::new().await;
    for _ in 0..3 {
        job.send("in_progress", json!({})).await;
    }
    assert_eq!(job.runs().await.len(), 3);
    let backlog = Connection::open(job.server.data_dir().join("backlog.sqlite3")).unwrap();
    let keep = "CREATE TRIGGER keep BEFORE DELETE ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(keep).unwrap();
    job.pass(60);
    job.send("ok", json!({})).await;
    let started = Instant::now();
    while !job.browser.open(FIRST).await.html.contains("Succeeded") {
        assert!(started.elapsed() < PATIENCE);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    soon(job.server.clock.next_deadline()).await;
    backlog.execute_batch("DROP TRIGGER keep").unwrap();
    job.pass(1);
    let runs = job.runs().await;
    let in_progress = "00:00 In progress 1 min 1 s so far";
    assert_eq!(runs, ["00:00 Succeeded 1 min", in_progress, in_progress]);
}
