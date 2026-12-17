//! Data that expires by age, and the limits that protect the disk (ADRs 0008, 0014 and 0018).

use std::{fs, path::Path, time::Duration};

use serde_json::json;

use crate::{
    purging::fill,
    self_health::{open_self_health, section, until_it_says},
    support::{
        browser::{Browser, Page},
        extension::TestExtension,
        leftovers::{dangling, left_of},
        people::{set_up, sign_in},
        sdk::{
            Sdk, create_project, envelope, event_id, log, logs_envelope, open_until_it_shows,
            until_processed,
        },
        server::TestServer,
        shop::{ISSUE, Shop, history, state},
        soon,
    },
};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// Lets `days` pass, and signs in again, as sessions end after a week.
async fn pass(server: &TestServer, days: u32) -> Browser {
    server.clock.advance(DAY * days);
    sign_in(server, "amira@example.com").await.0
}

/// Opens `address` until it answers `status`.
pub async fn until_status(browser: &mut Browser, address: &str, status: u16) {
    let answers = async {
        while browser.open(address).await.status != status {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(answers).await;
}

/// Waits until Project 1 has no payloads left. They go after the rows of their Events.
pub(crate) async fn until_no_payloads(data_dir: &Path) {
    let are_gone = async {
        while !payload_days(data_dir, 1).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(are_gone).await;
}

/// The directories of the days of a Project's payloads.
fn payload_days(data_dir: &Path, project: i64) -> Vec<String> {
    let Ok(days) = fs::read_dir(data_dir.join(format!("events/p{project}"))) else {
        return Vec::new();
    };
    let mut days: Vec<_> = days
        .map(|day| day.unwrap().file_name().into_string().unwrap())
        .collect();
    days.sort();
    days
}

#[tokio::test]
async fn an_issue_keeps_its_title_counts_and_state_once_its_events_expire_and_a_later_one_joins_it()
{
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    shop.send("It broke", "1.0.0").await;
    let resolved = shop.press("Resolve now").await;
    assert_eq!(state(&resolved), "Resolved");
    let event = format!("{ISSUE}/events/{}", event_id(1));
    assert_eq!(shop.browser.open(&event).await.status, 200);
    assert_eq!(payload_days(shop.server.data_dir(), 1), ["2030-01-01"]);

    // Kept 90 whole days after the day on which they arrived.
    shop.server.clock.advance(DAY * 91 - Duration::from_secs(1));
    let mut browser = sign_in(&shop.server, "amira@example.com").await.0;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(browser.open(&event).await.status, 200);
    shop.server.clock.advance(Duration::from_secs(1));
    until_status(&mut browser, &event, 404).await;
    let payload = format!("{event}/payload");
    assert_eq!(browser.open(&payload).await.status, 404);
    until_no_payloads(shop.server.data_dir()).await;

    let issue = browser.open(ISSUE).await;
    issue.shows("<h1>It broke</h1>");
    issue.shows("<b>2 Events</b>");
    issue.shows("Its Events have expired.");
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue), ["Resolved by Amira Khan", "New Issue"]);
    let found = browser.open("/projects/1/issues?state=all&q=broke").await;
    let titles: Vec<_> = found.issues().into_iter().map(|it| it.title).collect();
    assert!(titles.contains(&"It broke".to_owned()), "{titles:?}");

    shop.browser = browser;
    shop.send("It broke", "1.0.1").await;
    let issue = shop.see(ISSUE).await;
    assert_eq!(state(&issue), "Open");
    assert_eq!(history(&issue)[0], "Regression");
    issue.shows("<b>3 Events</b>");
    assert_eq!(payload_days(shop.server.data_dir(), 1), ["2030-04-02"]);
}

/// The files of a Project's Logs, with what SQLite keeps beside them.
pub fn log_files(data_dir: &Path) -> Vec<String> {
    let Ok(files) = fs::read_dir(data_dir.join("logs")) else {
        return Vec::new();
    };
    let mut files: Vec<_> = files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sqlite3"))
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn logs_expire_in_whole_days_with_their_hourly_counts() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    sdk.log(&[log(60.0, "Paid early"), log(120.0, "Paid early")])
        .await;
    until_processed(&mut browser, &sdk, 1).await;
    server.clock.advance(DAY);
    sdk.log(&[log(86_460.0, "Paid later")]).await;
    until_processed(&mut browser, &sdk, 2).await;
    let both_days = "/projects/1/logs?from=2030-01-01T00:00&until=2030-01-03T00:00";
    let page = browser.open(both_days).await;
    assert_eq!(page.counts("Severity"), ["info 3"]);
    let days = ["p1-d2030-01-01.sqlite3", "p1-d2030-01-02.sqlite3"];
    assert_eq!(log_files(server.data_dir()), days);

    // Kept 30 whole days after their own.
    server.clock.advance(DAY * 30 - Duration::from_secs(1));
    let mut browser = sign_in(&server, "amira@example.com").await.0;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(log_files(server.data_dir()), days);
    server.clock.advance(Duration::from_secs(1));
    let is_gone = async {
        while log_files(server.data_dir()) != days[1..] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(is_gone).await;
    let beside = fs::read_dir(server.data_dir().join("logs")).unwrap();
    let beside: Vec<_> = beside
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("p1-d2030-01-01"))
        .collect();
    assert_eq!(beside, Vec::<String>::new());
    let page = open_until_counted(&mut browser, both_days, "info 1").await;
    let messages: Vec<_> = page.logs().into_iter().map(|it| it.message).collect();
    assert_eq!(messages, ["Paid later"]);
}

/// Opens `address` until its counts of severities are `counted`.
async fn open_until_counted(browser: &mut Browser, address: &str, counted: &str) -> Page {
    let counts = async {
        loop {
            let page = browser.open(address).await;
            if page.counts("Severity") == [counted] {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(counts).await
}

/// What expires of a Project, by the names that [`left_of`] gives them: with its Events, or with its Logs.
const EXPIRED: [&str; 10] = [
    "events",
    "event_tags",
    "event_names",
    "runs",
    "judgements",
    "losses",
    "log_counts",
    "log_names",
    "counted_logs",
    "events/p2",
];

#[tokio::test]
async fn runs_and_what_sdks_dropped_follow_events_and_whatever_issues_counted_stays() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    // Another Project, so that ids differ from the first.
    create_project(&mut browser, "Till").await;
    let (_, project) = fill(&server, &mut browser, "Shop").await;
    let monitor = format!("/projects/{project}/cron-monitors/1");
    let page = browser.open(&monitor).await;
    let stopped = browser.submit(&page, "Stop expecting runs", &[]).await;
    assert_eq!(stopped.status, 200);
    let before = left_of(server.data_dir(), project);
    let issues = before["issues"];

    server.clock.advance(DAY * 91);
    let is_expired = async {
        while left_of(server.data_dir(), project)
            .keys()
            .any(|table| EXPIRED.contains(&table.as_str()) || table.starts_with("logs/"))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(is_expired).await;
    let left = left_of(server.data_dir(), project);
    for stays in [
        "issues",
        "issue_tags",
        "issue_history",
        "issue_labels",
        "mutes",
        "mute_arrivals",
        "cron_issues",
        "releases",
        "event_hours",
        "regressions",
        "grouping_keys",
        "cron_monitors",
        "cron_environments",
        "saved_searches",
    ] {
        assert_eq!(left.get(stays), before.get(stays), "{stays}");
    }
    // The title of each Issue, by which it is still found.
    assert_eq!(left["event_index"], issues);
    assert_eq!(dangling(server.data_dir()), Vec::<String>::new());
}

const MIB: u64 = 1024 * 1024;

/// The Stop list, which every refusal names too.
const STOP_LIST: &str = "86400:transaction;span;replay;profile;profile_chunk;profile_chunk_ui;\
    metric_bucket;metric;trace_metric;session;attachment;feedback:organization:unsupported";

#[tokio::test]
async fn below_the_free_space_floor_events_and_logs_are_refused_and_check_ins_still_taken() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;

    // The floor is 512 MiB, and the free space is asked for once a second.
    server.disk.set_available(512 * MIB - 1);
    let answer = sdk
        .send(envelope(&event_id(2), &json!({ "message": "Late" })))
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    server.clock.advance(Duration::from_secs(1));
    let answer = sdk
        .send(envelope(&event_id(3), &json!({ "message": "Lost" })))
        .await;
    assert_eq!(answer.status, 429, "{answer:?}");
    let limits = format!("60:error:project:low_disk,{STOP_LIST}");
    assert_eq!(answer.header("x-sentry-rate-limits"), Some(&limits[..]));
    assert_eq!(answer.header("retry-after"), Some("60"));
    let answer = sdk
        .send(logs_envelope(&[log(0.0, "Paid"), log(1.0, "Paid")]))
        .await;
    assert_eq!(answer.status, 429, "{answer:?}");
    let limits = format!("60:log_item;log_byte:project:low_disk,{STOP_LIST}");
    assert_eq!(answer.header("x-sentry-rate-limits"), Some(&limits[..]));
    // Check-ins are still taken (ADR 0014).
    let schedule = json!({ "schedule": { "type": "crontab", "value": "@daily" } });
    let check_in = json!({ "monitor_slug": "backup", "status": "ok", "monitor_config": schedule });
    sdk.check_in(&check_in).await;
    open_until_it_shows(&mut browser, "/projects/1/cron-monitors", "<b>backup</b>").await;

    // The Operator learns of it.
    let health = open_self_health(&mut browser).await;
    let disk = section(&health, "Disk");
    let reached = "Free-space floor 512 MB. Reached since 1 Jan 2030, 00:00 UTC: Events and Logs are refused, and \
        Check-ins still taken.";
    assert!(disk.contains(reached), "{disk}");
    let dashboard = browser.open("/").await;
    dashboard.shows("Self-health needs attention.</b> The disk is below the free-space floor.");

    // Nothing is deleted early.
    server.clock.advance(Duration::from_secs(10));
    let line = "Refused in the last 24 hours:</b> 2 Logs while the disk of the server was nearly full, 1 Event \
        while the disk of the server was nearly full.";
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "Late").await;
    issues.shows("It broke");
    assert!(!issues.html.contains("Lost"));
    open_until_it_shows(&mut browser, "/projects/1/settings", line).await;

    // At the floor, there is room again.
    server.disk.set_available(512 * MIB);
    server.clock.advance(Duration::from_secs(1));
    sdk.capture(&event_id(3), &json!({ "message": "Found" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "Found").await;
    let health = open_self_health(&mut browser).await;
    let disk = section(&health, "Disk");
    assert!(
        disk.contains("Free-space floor 512 MB. Last reached 1 Jan 2030, 00:00 UTC."),
        "{disk}"
    );
    // The refusals still do, for a day.
    let dashboard = browser.open("/").await;
    let warning = "Self-health needs attention.</b> Data was refused because the server could not take it. <a";
    dashboard.shows(warning);
}

const SETTINGS: &str = "/organisation/settings";

#[tokio::test]
async fn an_operator_sets_the_retention_periods_and_what_is_older_goes_at_once() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.see(ISSUE).await;
    let event = format!("{ISSUE}/events/{}", event_id(1));
    let mut browser = pass(&shop.server, 10).await;
    let settings = browser.open(SETTINGS).await;
    let (_, shown) = settings.form("Save Retention periods");
    assert_eq!(
        (&shown["event_days"][..], &shown["log_days"][..]),
        ("90", "30")
    );
    let (_, shown) = settings.form("Save disk limits");
    assert_eq!(
        (&shown["free_space_floor"][..], &shown["log_disk_cap"][..]),
        ("0.5", "5")
    );

    for (typed, wrong) in [(("0", "30"), 0), (("90", "many"), 1), (("3651", "1.5"), 2)] {
        let fields = [("event_days", typed.0), ("log_days", typed.1)];
        let refused = browser
            .submit(&settings, "Save Retention periods", &fields)
            .await;
        assert_eq!(refused.status, 422);
        let problems = refused
            .html
            .matches("Enter a whole number of days from 1 to 3,650.");
        assert_eq!(problems.count(), if wrong == 2 { 2 } else { 1 });
        let (_, kept) = refused.form("Save Retention periods");
        assert_eq!(kept["log_days"], typed.1);
    }
    assert_eq!(browser.open(&event).await.status, 200);
    let fields = [("event_days", "10"), ("log_days", "7")];
    let saved = browser
        .submit(&settings, "Save Retention periods", &fields)
        .await;
    assert_eq!(saved.address, SETTINGS);
    let (_, shown) = saved.form("Save Retention periods");
    assert_eq!(
        (&shown["event_days"][..], &shown["log_days"][..]),
        ("10", "7")
    );
    assert_eq!(browser.open(&event).await.status, 200);
    let fields = [("event_days", "9"), ("log_days", "7")];
    browser
        .submit(&settings, "Save Retention periods", &fields)
        .await;
    until_status(&mut browser, &event, 404).await;
    browser.open(ISSUE).await.shows("Its Events have expired.");

    // They hold after a restart.
    let server = shop.server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let (_, shown) = browser.open(SETTINGS).await.form("Save Retention periods");
    assert_eq!(
        (&shown["event_days"][..], &shown["log_days"][..]),
        ("9", "7")
    );
}

/// Logs of the day that starts `day` days after the server's, which take more than 1 MiB in their file: their messages are
/// made up, so that they hardly compress.
fn noisy_logs(day: u32, batch: u32) -> Vec<serde_json::Value> {
    let mut state = u64::from(day * 1000 + batch + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let alphabet: Vec<char> = ('a'..='z').chain('A'..='Z').chain('0'..='9').collect();
    (0..350)
        .map(|number| {
            let message: String = (0..1500)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    alphabet[(state % alphabet.len() as u64) as usize]
                })
                .collect();
            let seconds = f64::from(day) * 86_400.0 + f64::from(number);
            log(seconds, &message)
        })
        .collect()
}

fn size_of_day(data_dir: &Path, day: &str) -> u64 {
    let files = fs::read_dir(data_dir.join("logs")).unwrap();
    files
        .map(|file| file.unwrap())
        .filter(|file| {
            file.file_name()
                .to_string_lossy()
                .starts_with(&format!("p1-d{day}"))
        })
        .map(|file| file.metadata().unwrap().len())
        .sum()
}

#[tokio::test]
async fn over_the_log_disk_cap_the_oldest_whole_days_go_first_unless_an_operator_turns_it_off() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let mut markers = 0;
    for day in 0..3 {
        sdk.log(&noisy_logs(day, 0)).await;
        markers += 1;
        until_processed(&mut browser, &sdk, markers).await;
        server.clock.advance(DAY);
    }
    let days = [
        "p1-d2030-01-01.sqlite3",
        "p1-d2030-01-02.sqlite3",
        "p1-d2030-01-03.sqlite3",
    ];
    assert_eq!(log_files(server.data_dir()), days);
    let mut browser = sign_in(&server, "amira@example.com").await.0;
    let sizes: Vec<_> = ["2030-01-01", "2030-01-02", "2030-01-03"]
        .map(|day| size_of_day(server.data_dir(), day))
        .to_vec();
    // Each holds more than 1 MiB, and less than 1.5 MiB.
    assert!(
        sizes.iter().all(|size| (1 << 20..3 << 19).contains(size)),
        "{sizes:?}"
    );

    // Over a cap of 0.003 GiB, which is about 3.1 MiB, the oldest day goes. Today's stays, however large.
    let settings = browser.open(SETTINGS).await;
    let fields = [("free_space_floor", "0.5"), ("log_disk_cap", "0.003")];
    let saved = browser.submit(&settings, "Save disk limits", &fields).await;
    assert_eq!(saved.address, SETTINGS);
    let is_gone = async {
        while log_files(server.data_dir()) != days[1..] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(is_gone).await;
    let reached = "Log disk cap 3.1 MB. Last reached 4 Jan 2030, 00:00 UTC: the oldest days of Logs went before \
        their Retention period.";
    until_it_says(&mut browser, "Disk", reached).await;
    let dashboard = browser.open("/").await;
    dashboard.shows("Self-health needs attention.</b> The Log disk cap made Logs go.");
    let today = "/projects/1/logs?from=2030-01-01T00:00&until=2030-01-04T00:00";
    open_until_counted(&mut browser, today, "info 700").await;

    for (typed, problem) in [
        (
            ("0.05", ""),
            "Enter a number of GiB of at least 0.1, such as 0.5.",
        ),
        (
            ("1", "0"),
            "Enter a number of GiB of at least 0.001, such as 5, or nothing for no cap.",
        ),
    ] {
        let fields = [("free_space_floor", typed.0), ("log_disk_cap", typed.1)];
        let refused = browser.submit(&saved, "Save disk limits", &fields).await;
        assert_eq!(refused.status, 422);
        assert!(refused.html.contains(problem), "{problem}");
    }
    // Without a cap, only age removes Logs.
    let fields = [("free_space_floor", "0.5"), ("log_disk_cap", "")];
    let saved = browser.submit(&saved, "Save disk limits", &fields).await;
    let (_, shown) = saved.form("Save disk limits");
    assert_eq!(shown["log_disk_cap"], "");
    let health = open_self_health(&mut browser).await;
    let disk = section(&health, "Disk");
    assert!(
        disk.ends_with("Log disk cap Off. Only age removes Logs."),
        "{disk}"
    );
    for batch in 3..9 {
        sdk.log(&noisy_logs(2, batch)).await;
    }
    until_processed(&mut browser, &sdk, markers + 1).await;
    server.clock.advance(DAY);
    let mut browser = sign_in(&server, "amira@example.com").await.0;
    sdk.log(&noisy_logs(3, 0)).await;
    until_processed(&mut browser, &sdk, markers + 2).await;
    server.clock.advance(Duration::from_secs(60));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(log_files(server.data_dir()).len(), 3);
}

#[tokio::test]
async fn an_extension_can_start_an_installation_without_the_log_disk_cap_and_an_operator_can_set_one()
 {
    let server = TestServer::start_with_extension(TestExtension::without_log_disk_cap()).await;
    let (mut browser, _) = set_up(&server).await;
    let settings = browser.open(SETTINGS).await;
    let (_, shown) = settings.form("Save disk limits");
    assert_eq!(
        (&shown["free_space_floor"][..], &shown["log_disk_cap"][..]),
        ("0.5", "")
    );
    let health = open_self_health(&mut browser).await;
    let disk = section(&health, "Disk");
    assert!(
        disk.ends_with("Log disk cap Off. Only age removes Logs."),
        "{disk}"
    );

    // What the Operator saves holds, also after a restart.
    let fields = [("free_space_floor", "0.5"), ("log_disk_cap", "2")];
    browser.submit(&settings, "Save disk limits", &fields).await;
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let (_, shown) = browser.open(SETTINGS).await.form("Save disk limits");
    assert_eq!(shown["log_disk_cap"], "2");
}

#[tokio::test]
async fn many_events_expire_in_small_steps_while_others_are_taken() {
    let mut shop = Shop::open().await;
    let other = Sdk::new(&create_project(&mut shop.browser, "Till").await);
    // Fewer at once than a listening socket takes.
    for group in 0..24 {
        let sending = (0..50).map(|number| {
            let sdk = shop.sdk.clone();
            tokio::spawn(async move {
                let event = json!({ "message": "It broke", "fingerprint": ["It broke"] });
                sdk.capture(&event_id(10_000 + group * 50 + number), &event)
                    .await;
            })
        });
        for sent in sending.collect::<Vec<_>>() {
            sent.await.unwrap();
        }
    }
    shop.see(ISSUE).await.shows("<b>1200 Events</b>");

    shop.server.clock.advance(DAY * 91);
    let mut browser = sign_in(&shop.server, "amira@example.com").await.0;
    other
        .capture(&event_id(1), &json!({ "message": "Meanwhile" }))
        .await;
    open_until_it_shows(&mut browser, ISSUE, "Its Events have expired.").await;
    open_until_it_shows(&mut browser, "/projects/2/issues", "Meanwhile").await;
    browser.open(ISSUE).await.shows("<b>1200 Events</b>");
    until_no_payloads(shop.server.data_dir()).await;
}
