//! Check-ins of jobs without an SDK, such as a shell script, which call a plain address.

use std::{process::Command, time::Duration};

use reqwest::{Client, Method};
use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    browser::Browser,
    jobs::{DAILY, Job, LIST, check_in, crontab, runs},
    people::{set_up, set_up_in},
    process::WarderProcess,
    sdk::{Answer, Sdk, answer, create_project, open_until_it_shows},
    server::TestServer,
    soon,
};

impl Job {
    /// Calls the address of the job `backup` with `query`, as `curl` does.
    async fn call(&self, method: Method, query: &str) -> Answer {
        let address = self.sdk.check_in_address("backup", query);
        answer(Client::new().request(method, address)).await
    }

    /// The same for a Check-in that must be accepted.
    async fn check_in(&self, query: &str) {
        let answer = self.call(Method::GET, query).await;
        assert_eq!((answer.status, &answer.body[..]), (200, "{}"), "{answer:?}");
    }
}

#[tokio::test]
async fn a_job_without_an_sdk_checks_in_by_get_and_by_post() {
    let mut job = Job::new().await;
    job.send("ok", json!({})).await;
    for (method, result) in [(Method::GET, "ok"), (Method::POST, "error")] {
        job.pass(3600);
        for status in ["in_progress", result] {
            let query = format!("?status={status}");
            let answer = job.call(method.clone(), &query).await;
            assert_eq!((answer.status, &answer.body[..]), (200, "{}"));
            // Otherwise something in between could answer the next one.
            assert_eq!(answer.header("cache-control"), Some("no-store"));
            job.pass(30);
        }
    }
    let expected = [
        "02:01 Failed 30 s",
        "01:00 Succeeded 30 s",
        "00:00 Succeeded Not reported",
    ];
    assert_eq!(job.runs().await, expected);
}

#[tokio::test]
async fn the_address_can_name_the_environment_the_run_and_how_long_it_took() {
    let mut job = Job::new().await;
    job.send("ok", json!({})).await;
    job.pass(3600);
    // Two that overlap. Such an id is what `uuidgen` prints.
    let first = "check_in_id=01234567-89AB-CDEF-0123-456789ABCDEF";
    let same = "check_in_id=0123456789abcdef0123456789abcdef";
    job.check_in(&format!("?status=in_progress&{first}")).await;
    job.pass(60);
    job.check_in("?status=in_progress").await;
    job.pass(60);
    job.check_in(&format!("?{same}&status=error")).await;
    // All zeros are the latest run in progress, and so is nothing, which a script may have put there.
    job.check_in("?status=ok&check_in_id=00000000000000000000000000000000&duration=&environment=")
        .await;
    job.check_in("?status=in_progress&check_in_id=").await;
    job.pass(60);
    job.check_in("?status=ok&duration=12.5&check_in_id=").await;
    job.check_in("?status=error&environment=north+%26%20south&duration=90")
        .await;
    let page = job.page().await;
    let expected = [
        "01:02 Succeeded 12.5 s",
        "01:01 Succeeded 1 min",
        "01:00 Failed 2 min",
        "00:00 Succeeded Not reported",
    ];
    assert_eq!(runs(&page, "production"), expected);
    let other = page.link("north &#38; south").expect("it has its own runs");
    let other = job.browser.open(&other).await;
    assert_eq!(
        runs(&other, "north &#38; south"),
        ["01:01 Failed 1 min 30 s"]
    );
}

#[tokio::test]
async fn check_ins_by_address_and_from_sdks_are_about_the_same_runs() {
    let mut job = Job::new().await;
    for number in 1..=20 {
        job.send("in_progress", json!({})).await;
        job.pass(1);
        job.check_in("?status=ok").await;
        assert_eq!(job.runs().await.len(), number);
    }
    assert!(
        job.runs()
            .await
            .iter()
            .all(|run| run.ends_with("Succeeded 1 s"))
    );
}

#[tokio::test]
async fn any_slug_can_be_in_the_address_and_its_last_slash_can_be_left_out() {
    let mut job = Job::new().await;
    for slug in ["a/b c+d%é?", "backup"] {
        let config = crontab(DAILY);
        let sent =
            json!({ "monitor_slug": slug, "status": "in_progress", "monitor_config": config });
        job.sdk.check_in(&sent).await;
    }
    let odd = job
        .sdk
        .check_in_address("a%2Fb%20c+d%25%C3%A9%3F", "?status=ok");
    assert_eq!(answer(Client::new().get(odd)).await.status, 200);
    let address = job.sdk.check_in_address("backup", "?status=error");
    let address = address.as_str().replace("/?", "?");
    assert_eq!(answer(Client::new().get(address)).await.status, 200);
    // As from an SDK, one that Warder does not know is accepted and ignored.
    let unknown = job.sdk.check_in_address("unknown", "?status=ok");
    assert_eq!(answer(Client::new().get(unknown)).await.status, 200);
    assert_eq!(job.runs().await, ["00:00 Failed 0 s"]);
    let list = job.browser.open(LIST).await;
    let odd = job
        .browser
        .open(&list.link("<b>a/b c+d%é?</b>").unwrap())
        .await;
    assert_eq!(runs(&odd, "production"), ["00:00 Succeeded 0 s"]);
    assert!(!list.html.contains("unknown"));
}

#[tokio::test]
async fn a_mistake_in_the_address_is_explained_and_counted() {
    let mut job = Job::new().await;
    job.send("ok", json!({})).await;
    let long = "a".repeat(2049);
    let status = "the status of the Check-in must be in_progress, ok or error, as in ?status=ok";
    let id = "the check_in_id of the Check-in must be 32 hexadecimal digits, such as a UUID";
    let duration =
        "the duration of the Check-in must be in seconds, such as 12.5, and at most a year";
    let environment = "the environment of the Check-in is too long";
    let slug = "the slug of the Check-in is missing or too long";
    let mistakes = [
        ("backup", String::new(), status),
        ("backup", "?".to_owned(), status),
        ("backup", "?status=".to_owned(), status),
        ("backup", "?status=OK".to_owned(), status),
        ("backup", "?status=success".to_owned(), status),
        ("backup", "?status=missed".to_owned(), status),
        ("backup", "?status=ok&check_in_id=7".to_owned(), id),
        ("backup", "?status=ok&duration=2m".to_owned(), duration),
        ("backup", "?status=ok&duration=-1".to_owned(), duration),
        ("backup", "?status=ok&duration=NaN".to_owned(), duration),
        ("backup", "?status=ok&duration=1e9".to_owned(), duration),
        (
            "backup",
            format!("?status=ok&environment={long}"),
            environment,
        ),
        ("", "?status=ok".to_owned(), slug),
        ("%20", "?status=ok".to_owned(), slug),
        (&long, "?status=ok".to_owned(), slug),
    ];
    for (slug, query, why) in &mistakes {
        for method in [Method::GET, Method::POST] {
            let address = job.sdk.check_in_address(slug, query);
            let answer = answer(Client::new().request(method, address)).await;
            assert_eq!(answer.status, 400, "{query:.50}");
            assert_eq!(answer.body, json!({ "detail": why }).to_string());
            assert_eq!(answer.header("x-sentry-error"), Some(*why));
        }
    }
    // Nobody learns more without the key.
    let mut stranger = job.sdk.clone();
    stranger.dsn.set_username(&"0".repeat(32)).unwrap();
    for query in ["?status=ok", "?status=wrong"] {
        let address = stranger.check_in_address("backup", query);
        let answer = answer(Client::new().get(address)).await;
        assert_eq!(answer.status, 403);
        assert!(
            answer
                .body
                .contains("the DSN is wrong, or its key was revoked")
        );
    }
    assert_eq!(job.runs().await, ["00:00 Succeeded Not reported"]);
    job.pass(10);
    let line = "30 Check-ins that could not be read.";
    open_until_it_shows(&mut job.browser, LIST, line).await;
}

/// Sends so many Check-ins of a job that nobody watches, as an SDK does.
async fn send_many(job: &Job, count: usize) {
    let item = format!(
        "{{\"type\":\"check_in\"}}\n{}\n",
        check_in("ok", &json!({}))
    );
    let item = item.replace("backup", "other");
    for _ in 0..count / 100 {
        let envelope = format!("{{}}\n{}", item.repeat(100));
        assert_eq!(job.sdk.send(envelope).await.status, 200);
    }
}

#[tokio::test]
async fn the_limit_of_3000_a_minute_is_for_both_and_no_run_is_missed_because_of_it() {
    let mut job = Job::with(crontab("0 * * * *")).await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    job.pass(3600);
    send_many(&job, 2900).await;
    for _ in 0..100 {
        let address = job.sdk.check_in_address("other", "?status=ok");
        assert_eq!(answer(Client::new().get(address)).await.status, 200);
    }
    // The only one that is refused is the one of the job.
    let refused = job.call(Method::GET, "?status=ok").await;
    assert_eq!(refused.status, 429);
    let limits = refused.header("x-sentry-rate-limits").unwrap();
    assert!(
        limits.starts_with("60:monitor:project:check_in_limit,86400:transaction;"),
        "{limits}"
    );
    assert_eq!(refused.header("retry-after"), Some("60"));
    job.pass(60);
    let first = "00:00 | Succeeded | 00:00 | Not reported";
    job.until("production", "02:00", &[first]).await;
    let line = "1 Check-in over the limit of 3,000 a minute";
    open_until_it_shows(&mut job.browser, LIST, line).await;
}

#[tokio::test]
async fn no_run_is_missed_because_a_call_could_not_be_saved() {
    let mut job = Job::with(crontab("0 * * * *")).await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    job.pass(3600);
    let backlog = Connection::open(job.server.data_dir().join("backlog.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER full BEFORE INSERT ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(refuse).unwrap();
    assert_eq!(job.call(Method::GET, "?status=ok").await.status, 500);
    backlog.execute_batch("DROP TRIGGER full").unwrap();
    job.pass(60);
    let first = "00:00 | Succeeded | 00:00 | Not reported";
    job.until("production", "02:00", &[first]).await;
}

/// How many requests wait for something for so many seconds.
fn waiting(job: &Job, seconds: u64) -> usize {
    let until = job.server.clock.now() + Duration::from_secs(seconds);
    let deadlines = job.server.clock.deadlines();
    deadlines.iter().filter(|it| **it == until).count()
}

#[tokio::test]
async fn a_call_waits_for_the_room_of_check_ins_for_ten_seconds() {
    for is_there_room_in_time in [true, false] {
        let mut job = Job::new().await;
        job.send("ok", json!({})).await;
        job.until_recorded().await;
        // Each has room for all that it promises, or waits for that.
        let large = format!("{{}}\n{{\"type\":\"check_in\"}}\n{}", "a".repeat(99_000));
        let mut stalled = Vec::new();
        for _ in 0..25 {
            stalled.push(job.sdk.stall("", large.as_bytes()).await);
        }
        let until = async |without_room: &dyn Fn(usize) -> bool| {
            let wait = async {
                while !without_room(waiting(&job, 10)) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            soon(wait).await;
        };
        until(&|count| count > 0 && count + waiting(&job, 30) == 25).await;
        let before = waiting(&job, 10);
        let address = job.sdk.check_in_address("backup", "?status=ok");
        let call = tokio::spawn(answer(Client::new().get(address)));
        until(&|count| count == before + 1).await;
        if is_there_room_in_time {
            drop(stalled);
            assert_eq!(soon(call).await.unwrap().status, 200);
            assert_eq!(job.runs().await.len(), 2);
            continue;
        }
        job.pass(10);
        let refused = soon(call).await.unwrap();
        assert_eq!(refused.status, 429);
        let limits = refused.header("x-sentry-rate-limits").unwrap();
        assert!(
            limits.contains(":monitor:project:no_room,86400:"),
            "{limits}"
        );
        drop(stalled);
        assert_eq!(job.runs().await.len(), 1);
    }
}

/// What a shell calls with `curl` when it runs `script`.
fn called(script: &str) -> Vec<String> {
    let curl = "curl() { for last; do :; done; printf '%s\\n' \"$last\"; }";
    let script = format!("{curl}\n{script}");
    let shell = Command::new("sh").args(["-c", &script]).output().unwrap();
    assert!(shell.status.success(), "{script}: {shell:?}");
    let called = String::from_utf8(shell.stdout).unwrap();
    called.lines().map(str::to_owned).collect()
}

/// What cron runs for a line with these times. It ends a command at a percent sign without a backslash.
#[track_caller]
fn command(line: &str, times: &str) -> String {
    assert_eq!(line.lines().count(), 1, "{line}");
    let command = line.strip_prefix(times).unwrap_or_else(|| panic!("{line}"));
    let plain = command.replace("\\%", "");
    assert!(!plain.contains('%'), "{line}");
    command.replace("\\%", "%")
}

#[tokio::test]
async fn the_page_shows_the_address_and_examples_that_work() {
    // A path may have what means something to a shell.
    let server = TestServer::start_at("https://example.com/a$b").await;
    let (mut browser, _) = set_up(&server).await;
    let projects = browser.open("/a$b/projects").await;
    let fields = [("name", "Shop")];
    let settings = browser.submit(&projects, "Create Project", &fields).await;
    let key = Sdk::new(&settings).dsn.username().to_owned();
    let real = server.url("").replace("http://", &format!("http://{key}@"));
    let sdk = Sdk::with_dsn(&format!("{real}/a$b/1"));
    let hourly = json!({ "schedule": { "type": "interval", "value": 1, "unit": "hour" } });
    for (slug, environment, config) in [
        ("backup", "production", crontab("0 2 * * 1-5")),
        ("50% of $HOME/`x`", "north & south", hourly),
    ] {
        sdk.check_in(&json!({
            "monitor_slug": slug, "environment": environment, "status": "ok", "monitor_config": config,
        }))
        .await;
    }
    let list = "/a$b/projects/1/cron-monitors";
    let start = format!("https://example.com/a$b/api/1/cron/backup/{key}/?status=");
    let odd = "50%25%20of%20%24HOME%2F%60x%60";
    let odd = format!("https://example.com/a$b/api/1/cron/{odd}/{key}/?status=");
    for (name, start, end, times) in [
        ("backup", start, "", "0 2 * * 1-5 "),
        (
            "50% of $HOME/`x`",
            odd,
            "&environment=north+%26+south",
            "SCHEDULE ",
        ),
    ] {
        let name = format!("<b>{name}</b>");
        let list = open_until_it_shows(&mut browser, list, &name).await;
        let page = browser.open(&list.link(&name).unwrap()).await;
        let address = page.code_after(">Check in without an SDK</h2>");
        assert_eq!(address, format!("{start}ok{end}"));
        let line = page.code_after(">In a crontab</h3>");
        let script = page.code_after("that takes too long</summary>");
        let line = command(&line, times);
        for (job, result) in [("true", "ok"), ("false", "error")] {
            let with_job = |text: &str| text.replace("/path/to/job", job);
            let last = format!("{start}{result}{end}");
            assert_eq!(called(&with_job(&line)), [&last[..]]);
            let first = format!("{start}in_progress{end}");
            assert_eq!(called(&with_job(&script)), [&first[..], &last]);
            for address in [first, last] {
                let address = address.replace("https://example.com", &server.url(""));
                assert_eq!(answer(Client::new().get(address)).await.status, 200);
            }
        }
        // The first Check-in, and two runs.
        let count = async {
            while browser
                .open(&page.address)
                .await
                .html
                .matches("<tr><td>")
                .count()
                < 3
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(count).await;
    }
}

#[tokio::test]
async fn the_page_has_no_address_while_the_project_has_no_key() {
    let mut job = Job::new().await;
    job.send("ok", json!({})).await;
    let page = job.page().await;
    let before = page.code_after(">Check in without an SDK</h2>");
    let settings = job.browser.open("/projects/1/settings").await;
    let without = job.browser.submit(&settings, "Revoke key", &[]).await;
    let page = job.browser.open(&page.address).await;
    let section = page.section("Check in without an SDK").unwrap();
    assert!(section.starts_with("No active key."), "{section}");
    assert!(page.code().is_empty());
    assert_eq!(page.link("Open the keys").unwrap(), "/projects/1/settings");
    assert_eq!(answer(Client::new().get(&before)).await.status, 403);

    job.browser.submit(&without, "Create key", &[]).await;
    let page = job.browser.open(&page.address).await;
    let after = page.code_after(">Check in without an SDK</h2>");
    assert_ne!(after, before);
    assert_eq!(answer(Client::new().get(&after)).await.status, 200);
}

/// The address holds the key.
#[tokio::test]
async fn nothing_of_the_address_is_in_the_log() {
    let data_dir = tempfile::tempdir().unwrap();
    let warder = WarderProcess::start(data_dir.path());
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let call = async |query: &str| {
        let address = sdk.check_in_address("backup", query);
        answer(Client::new().get(address)).await.status
    };
    assert_eq!(call("?status=ok").await, 200);
    assert_eq!(call("?status=wrong").await, 400);
    let backlog = Connection::open(data_dir.path().join("backlog.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER full BEFORE INSERT ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(refuse).unwrap();
    assert_eq!(call("?status=ok").await, 500);
    drop(backlog);
    let exited = warder.stop();
    assert_eq!(exited.logged("the Backlog could not be written"), 1);
    for line in &exited.log {
        let line = line.to_string();
        assert!(!line.contains(sdk.dsn.username()), "{line}");
        assert!(!line.contains("/cron/"), "{line}");
    }
}
