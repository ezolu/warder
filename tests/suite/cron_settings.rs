//! What an Owner or Admin does with a Cron Monitor on its page: creating it, changing its settings, stopping to expect
//! runs, and deleting it. Time starts on 1 January 2030 at 00:00 UTC.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    browser::Page,
    jobs::{End, Job, LIST, badge, check_in, crontab, settings},
    people::{join, manage},
    sdk::{event_id, open_until_it_shows, until_processed},
    shop::{history, state},
    soon,
};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// The page with the form for a new one.
const NEW: &str = "/projects/1/cron-monitors/new";
/// The page of the first.
const FIRST: &str = "/projects/1/cron-monitors/1";

/// What the page says about the field called `name`, if that is wrong.
fn problem(page: &Page, name: &str) -> Option<String> {
    let start = format!("<p class=\"field-error\" id=\"{name}-note\">");
    let (_, problem) = page.html.split_once(&start)?;
    Some(problem.split('<').next().unwrap().to_owned())
}

impl Job {
    /// Creates the Cron Monitor of the job on a page, with `fields` besides its slug.
    async fn create(&mut self, fields: &[(&str, &str)]) -> Page {
        let form = self.browser.open(NEW).await;
        let fields = [&[("slug", "backup")], fields].concat();
        let button = "Create Cron Monitor";
        self.browser.submit(&form, button, &fields).await
    }

    /// Checks in without any settings.
    async fn call_in(&mut self, status: &str) {
        self.sdk.check_in(&check_in(status, &json!({}))).await;
        self.until_recorded().await;
    }
}

#[tokio::test]
async fn one_is_created_with_every_setting_and_waits_for_its_first_check_in() {
    let mut job = Job::new().await;
    let list = job.browser.open(LIST).await;
    assert_eq!(list.link_in_rail("New Cron Monitor").unwrap(), NEW);
    let fields = [
        ("name", " Nightly backup "),
        ("schedule", "crontab"),
        ("crontab", "0  2 * * *"),
        ("time_zone", "europe/london"),
        ("may_start_late", "5"),
        ("may_take", "60"),
        ("failures_to_open", "2"),
        ("successes_to_resolve", "3"),
    ];
    let page = job.create(&fields).await;
    assert_eq!(page.address, FIRST);
    page.shows("<h1>Nightly backup</h1>");
    page.shows("Waiting for the first Check-in");
    assert_eq!(
        settings(&page),
        "Name Nightly backup Slug backup Schedule 0 2 * * * Time zone Europe/London \
        May start late by 5 min May take up to 60 min Opens an Issue after 2 failures in a row \
        Resolves it after 3 successes in a row"
    );
    // It says how the job can check in, and nothing is missed before it does.
    let address = job.sdk.check_in_address("backup", "?status=ok");
    assert_eq!(page.code()[0], address.as_str());
    let list = job.browser.open(LIST).await;
    list.shows("<b>Nightly backup</b>");
    list.shows("Waiting for the first Check-in");
    job.pass(48 * HOUR);
    job.until_recorded().await;
    let page = job.browser.open(FIRST).await;
    page.shows("Waiting for the first Check-in");

    let answer = reqwest::get(address).await.unwrap();
    assert_eq!(answer.status(), 200);
    let page = open_until_it_shows(&mut job.browser, FIRST, "Runs in production").await;
    page.shows("Next run expected 3 Jan 2030, 02:00 UTC");
    assert!(!page.html.contains("Waiting for"));
}

#[tokio::test]
async fn without_anything_else_a_new_one_has_the_defaults() {
    let mut job = Job::new().await;
    let page = job.create(&[("crontab", "@hourly")]).await;
    let rest = "May start late by 1 min May take up to 30 min Opens an Issue after 1 failure \
        Resolves it after 1 success";
    let expected = format!("Name backup Slug backup Schedule @hourly Time zone UTC {rest}");
    assert_eq!(settings(&page), expected);

    let fields = [
        ("slug", "stock sync/1"),
        ("schedule", "interval"),
        ("every", "15"),
        ("unit", "minute"),
        // Not shown then, whatever is in them.
        ("crontab", "nonsense"),
        ("time_zone", "nonsense"),
    ];
    let page = job.create(&fields).await;
    let expected = format!("Name stock sync/1 Slug stock sync/1 Schedule Every 15 minutes {rest}");
    assert_eq!(settings(&page), expected);
}

#[tokio::test]
async fn what_is_wrong_is_explained_and_nothing_is_created() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@daily"), ("slug", "taken")])
        .await;
    let long = "a".repeat(101);
    let minutes = "Enter a whole number from 1 to 527,040.";
    let count = "Enter a whole number from 1 to 1,000.";
    let crontab = "Enter five fields, such as 0 2 * * *";
    let interval = |every, unit| vec![("schedule", "interval"), ("every", every), ("unit", unit)];
    for (fields, field, expected) in [
        (vec![("slug", " ")], "slug", "Enter a slug."),
        (vec![("slug", &long)], "slug", "Use at most 100 characters."),
        (
            vec![("slug", "a\nb")],
            "slug",
            "Use only ordinary characters.",
        ),
        (
            vec![("slug", "taken")],
            "slug",
            "This Project already has a Cron Monitor with this slug.",
        ),
        (vec![("name", &long)], "name", "Use at most 100 characters."),
        (vec![("crontab", "")], "crontab", crontab),
        (vec![("crontab", "0 0 30 2 *")], "crontab", crontab),
        // With seconds, which would be more than once a minute.
        (vec![("crontab", "*/30 * * * * *")], "crontab", crontab),
        (
            interval("30", "second"),
            "every",
            "A job can run at most once a minute.",
        ),
        (
            interval("0", "minute"),
            "every",
            "Enter a whole number from 1 to 5,270,400.",
        ),
        (
            interval("0.5", "hour"),
            "every",
            "Enter a whole number from 1 to 87,840.",
        ),
        (
            interval("11", "year"),
            "every",
            "Enter a whole number from 1 to 10.",
        ),
        (
            vec![("time_zone", "Mars/Olympus")],
            "time_zone",
            "There is no such time zone.",
        ),
        (vec![("may_start_late", "0")], "may_start_late", minutes),
        (vec![("may_take", "527041")], "may_take", minutes),
        (vec![("failures_to_open", "")], "failures_to_open", count),
        (
            vec![("successes_to_resolve", "1001")],
            "successes_to_resolve",
            count,
        ),
    ] {
        let fields = [&[("crontab", "5 4 * * *"), ("may_take", "77")], &fields[..]].concat();
        let refused = job.create(&fields).await;
        assert_eq!(refused.status, 422, "{fields:?}");
        let said = problem(&refused, field).unwrap_or_default();
        assert!(said.starts_with(expected), "{fields:?}: {said:?}");
        assert_eq!(refused.html.matches("field-error").count(), 1, "{fields:?}");
        // Everything that was typed is still there.
        let (_, kept) = refused.form("Create Cron Monitor");
        for (name, value) in fields.iter().filter(|(_, value)| *value != "second") {
            let last = fields.iter().rfind(|(it, _)| it == name).unwrap();
            assert!(last.1 != *value || kept[*name] == *value, "{name}");
        }
    }
    let list = job.browser.open(LIST).await;
    assert_eq!(list.html.matches("class=\"cron-environments\"").count(), 1);
}

/// Whether the form with `button` is open before anyone asks for it.
fn is_open(page: &Page, button: &str) -> bool {
    let forms = page.html.split("<details").skip(1);
    let mut forms = forms.map(|it| it.split("</details>").next().unwrap());
    let form = forms.find(|form| form.contains(&format!(">{button}</button>")));
    form.unwrap().split('>').next().unwrap().ends_with(" open")
}

#[tokio::test]
async fn each_setting_is_changed_in_place() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@hourly")]).await;
    let mut expected =
        "Name backup Slug backup Schedule @hourly Time zone UTC May start late by 1 min \
        May take up to 30 min Opens an Issue after 1 failure Resolves it after 1 success"
            .to_owned();
    let interval = [("schedule", "interval"), ("every", "2"), ("unit", "day")];
    let crontab = [("schedule", "crontab"), ("crontab", "0 3 * * *")];
    for (button, fields, before, after) in [
        (
            "Save name",
            &[("name", "Nightly")][..],
            "Name backup",
            "Name Nightly",
        ),
        (
            "Save time zone",
            &[("time_zone", "Asia/Karachi")],
            "zone UTC",
            "zone Asia/Karachi",
        ),
        (
            "Save schedule",
            &interval,
            "@hourly Time zone Asia/Karachi",
            "Every 2 days",
        ),
        // The time zone is still known.
        (
            "Save schedule",
            &crontab,
            "Every 2 days",
            "0 3 * * * Time zone Asia/Karachi",
        ),
        (
            "Save late start",
            &[("may_start_late", "7")],
            "late by 1 min",
            "late by 7 min",
        ),
        (
            "Save time limit",
            &[("may_take", "1500")],
            "to 30 min",
            "to 1,500 min",
        ),
        (
            "Save failures",
            &[("failures_to_open", "4")],
            "1 failure",
            "4 failures in a row",
        ),
        (
            "Save successes",
            &[("successes_to_resolve", "2")],
            "1 success",
            "2 successes in a row",
        ),
        // Without a name, it is called by its slug again.
        ("Save name", &[("name", "")], "Name Nightly", "Name backup"),
    ] {
        let page = job.browser.open(FIRST).await;
        assert!(!is_open(&page, button), "{button}");
        let saved = job.browser.submit(&page, button, fields).await;
        assert_eq!((saved.status, &saved.address[..]), (200, FIRST), "{button}");
        assert!(expected.contains(before), "{before}: {expected}");
        expected = expected.replacen(before, after, 1);
        assert_eq!(settings(&saved), expected);
    }

    let page = job.browser.open(FIRST).await;
    for (button, name, value) in [
        ("Save name", "name", "a\nb"),
        ("Save schedule", "crontab", "* * * * * *"),
        ("Save time zone", "time_zone", "Mars"),
        ("Save late start", "may_start_late", "0"),
        ("Save time limit", "may_take", "long"),
        ("Save failures", "failures_to_open", "-1"),
        ("Save successes", "successes_to_resolve", ""),
    ] {
        let refused = job.browser.submit(&page, button, &[(name, value)]).await;
        assert_eq!(refused.status, 422, "{button}");
        assert!(problem(&refused, name).is_some(), "{button}");
        assert_eq!(refused.form(button).1[name], value);
        assert_eq!(
            refused
                .html
                .matches("<details class=\"inline\" open")
                .count(),
            1
        );
        assert!(is_open(&refused, button));
        assert_eq!(settings(&refused), expected);
    }
    assert_eq!(settings(&job.browser.open(FIRST).await), expected);
    // Nothing on the page changes the slug, and nothing else does.
    let (action, mut fields) = page.form("Save name");
    fields.insert("slug".to_owned(), "other".to_owned());
    let saved = job.browser.post(&action, &fields).await;
    assert_eq!(settings(&saved), expected);
}

#[tokio::test]
async fn what_code_sets_is_locked_until_a_run_starts_without_sending_it() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@hourly")]).await;
    let before = job.browser.open(FIRST).await;
    let mut config = crontab("0 2 * * *");
    config["max_runtime"] = 10.into();
    let sent = json!({ "monitor_config": config, "environment": "staging" });
    job.sdk.check_in(&check_in("in_progress", &sent)).await;
    job.until_recorded().await;

    let page = job.browser.open(FIRST).await;
    let code = "Set by your code";
    let locked = format!(
        "Name backup Slug backup Schedule 0 2 * * * {code} Time zone UTC May start late by 1 min \
        May take up to 10 min {code} Opens an Issue after 1 failure Resolves it after 1 success"
    );
    assert_eq!(settings(&page), locked);
    for (button, is_offered) in [
        ("Save name", true),
        ("Save schedule", false),
        ("Save time zone", true),
        ("Save late start", true),
        ("Save time limit", false),
        ("Save failures", true),
        ("Save successes", true),
    ] {
        assert_eq!(page.offers(button), is_offered, "{button}");
    }
    // Someone still had the page from before.
    for (button, fields) in [
        ("Save schedule", [("crontab", "5 5 * * *")]),
        ("Save time limit", [("may_take", "99")]),
    ] {
        let refused = job.browser.submit(&before, button, &fields).await;
        assert_eq!(refused.status, 409, "{button}");
        assert!(refused.html.contains("<b>Your code sets this now</b>"));
        assert_eq!(settings(&refused), locked);
    }
    let renamed = job
        .browser
        .submit(&page, "Save name", &[("name", "Nightly")])
        .await;
    // It leads back to the same Environment.
    renamed.shows(">Runs in staging</h2>");
    let locked = locked.replacen("backup", "Nightly", 1);
    assert_eq!(settings(&renamed), locked);

    // The end of that run changes nothing, and neither does the name matter to the job.
    let staging = json!({ "environment": "staging" });
    job.sdk.check_in(&check_in("ok", &staging)).await;
    job.until_recorded().await;
    assert_eq!(settings(&job.browser.open(FIRST).await), locked);
    job.sdk.check_in(&check_in("in_progress", &staging)).await;
    job.until_recorded().await;
    let page = job.browser.open(FIRST).await;
    let unlocked = locked.replace(&format!(" {code}"), "");
    assert_eq!(settings(&page), unlocked);
    let saved = job
        .browser
        .submit(&page, "Save time limit", &[("may_take", "20")])
        .await;
    assert_eq!(settings(&saved), unlocked.replace("10 min", "20 min"));
    // So does what was changed here, until code sets it again.
    job.sdk.check_in(&check_in("ok", &sent)).await;
    job.until_recorded().await;
    assert_eq!(settings(&job.browser.open(FIRST).await), locked);
}

#[tokio::test]
async fn another_schedule_counts_at_once_for_what_is_expected() {
    let mut job = Job::new().await;
    let page = job
        .create(&[("crontab", "0 * * * *"), ("may_start_late", "5")])
        .await;
    // Nothing is expected before the first Check-in, whatever the schedule.
    let half_past = [("crontab", "30 * * * *")];
    job.browser.submit(&page, "Save schedule", &half_past).await;
    job.pass(2 * HOUR);
    job.until_recorded().await;
    job.browser
        .open(FIRST)
        .await
        .shows("Waiting for the first Check-in");
    job.call_in("ok").await;
    let first = "Extra | Succeeded | 02:00 | Not reported";
    job.until("production", "02:30", &[first]).await;

    let page = job.browser.open(FIRST).await;
    let fields = [("crontab", "15,45 * * * *")];
    job.browser.submit(&page, "Save schedule", &fields).await;
    job.until("production", "02:15", &[first]).await;
    job.pass(20 * MINUTE);
    let missed = "02:15 | Missed | Not started | –";
    job.until("production", "02:45", &[missed, first]).await;

    // It may now start later than that.
    job.pass(29 * MINUTE);
    let late = [("may_start_late", "20")];
    let page = job.browser.open(FIRST).await;
    job.browser.submit(&page, "Save late start", &late).await;
    job.pass(15 * MINUTE);
    job.until_recorded().await;
    job.until("production", "02:45", &[missed, first]).await;
    job.pass(MINUTE);
    let again = "02:45 | Missed | Not started | –";
    job.until("production", "03:15", &[again, missed, first])
        .await;

    let page = job.browser.open(FIRST).await;
    let zone = [("time_zone", "Asia/Kolkata")];
    let saved = job
        .browser
        .submit(&page, "Save schedule", &[("crontab", "0 12 * * *")])
        .await;
    saved.shows("Next run expected 1 Jan 2030, 12:00 UTC");
    let saved = job.browser.submit(&saved, "Save time zone", &zone).await;
    saved.shows("Next run expected 1 Jan 2030, 06:30 UTC");
}

/// Otherwise the same run would be missed as well.
#[tokio::test]
async fn a_run_that_started_early_is_not_expected_again_after_a_change() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "0 * * * *")]).await;
    job.call_in("ok").await;
    job.pass(HOUR - 30);
    job.call_in("ok").await;
    let early = "01:00 | Succeeded | 00:59 | Not reported";
    let first = "00:00 | Succeeded | 00:00 | Not reported";
    job.until("production", "02:00", &[early, first]).await;
    let page = job.browser.open(FIRST).await;
    let fields = [("crontab", "0 */1 * * *")];
    job.browser.submit(&page, "Save schedule", &fields).await;
    job.until("production", "02:00", &[early, first]).await;
}

#[tokio::test]
async fn another_name_is_also_that_of_its_issues() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@hourly"), ("name", "Old one")])
        .await;
    for environment in ["production", "staging"] {
        let sent = json!({ "environment": environment, "check_in_id": event_id(1) });
        job.sdk.check_in(&check_in("error", &sent)).await;
    }
    job.until_recorded().await;
    let page = job.browser.open(FIRST).await;
    job.browser
        .submit(&page, "Save name", &[("name", "Nightly")])
        .await;
    for (issue, environment) in [(1, "production"), (2, "staging")] {
        let issue = job
            .browser
            .open(&format!("/projects/1/issues/{issue}"))
            .await;
        issue.shows(&format!("<h1>Nightly is failing in {environment}</h1>"));
    }
    for (asked, count) in [
        ("q=nightly", 2),
        ("q=old", 0),
        ("q=backup", 2),
        ("q=nightly&environment=staging", 1),
        ("environment=production", 1),
    ] {
        for list in ["/issues", "/projects/1/issues"] {
            let found = job.browser.open(&format!("{list}?{asked}")).await;
            assert_eq!(
                (found.status, found.issues().len()),
                (200, count),
                "{asked}"
            );
        }
    }
    // A new one has the new name, too.
    let sent = json!({ "environment": "test" });
    job.sdk.check_in(&check_in("error", &sent)).await;
    job.until_recorded().await;
    let found = job.browser.open("/issues?environment=test").await;
    assert_eq!(found.issues()[0].title, "Nightly is failing in test");
}

const STOP: &str = "Stop expecting runs";
const DELETE: &str = "Delete Cron Monitor";

/// The page of the first Issue.
const ISSUE: &str = "/projects/1/issues/1";

#[tokio::test]
async fn runs_stop_being_expected_in_one_environment_until_its_next_check_in() {
    let mut job = Job::new().await;
    let page = job
        .create(&[("crontab", "0 * * * *"), ("may_start_late", "5")])
        .await;
    // There is nothing to stop yet.
    assert!(!page.offers(STOP));
    for environment in ["production", "staging"] {
        let sent = json!({ "environment": environment });
        job.sdk.check_in(&check_in("error", &sent)).await;
    }
    job.until_recorded().await;
    job.pass(10 * MINUTE);
    let staging = format!("{FIRST}?environment=staging");
    let page = job.browser.open(&staging).await;
    assert!(!is_open(&page, STOP));
    let stopped = job.browser.submit(&page, STOP, &[]).await;
    assert_eq!((stopped.status, &stopped.address[..]), (200, &staging[..]));
    stopped.shows("<b>Not expecting runs since 1 Jan 2030, 00:10 UTC.</b> Amira Khan stopped it.");
    stopped.shows("The Issue of this job in staging is resolved.");
    assert!(!stopped.html.contains("Next run expected"));
    assert!(!stopped.offers(STOP));
    job.browser
        .open(LIST)
        .await
        .shows("Waiting for the next Check-in");

    let issue = job.browser.open("/projects/1/issues/2").await;
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue), ["Resolved by Amira Khan", "New Issue"]);
    let said = issue.section("History").unwrap();
    assert!(
        said.contains("00:10 UTC · Its runs are not expected for now"),
        "{said}"
    );
    issue.shows("The next failure will reopen it.");
    // The other goes on as it was.
    assert_eq!(state(&job.browser.open(ISSUE).await), "Open");
    let first = "00:00 | Failed | 00:00 | Not reported";
    job.until("production", "01:00", &[first]).await;

    // Whoever still has the page from before changes nothing.
    job.pass(HOUR);
    let again = job.browser.submit(&page, STOP, &[]).await;
    again.shows("since 1 Jan 2030, 00:10 UTC");
    let missed = "01:00 | Missed | Not started | –";
    job.until("production", "02:00", &[missed, first]).await;
    let mut job = job.down(End::Crash, 10 * MINUTE).await;
    // Another schedule does not start it either.
    let page = job.browser.open(FIRST).await;
    let fields = [("crontab", "30 * * * *")];
    job.browser.submit(&page, "Save schedule", &fields).await;
    job.until("staging", "", &[first]).await;

    job.pass(24 * HOUR);
    job.sdk
        .check_in(&check_in("ok", &json!({ "environment": "staging" })))
        .await;
    job.until_recorded().await;
    let page = job.browser.open(&staging).await;
    page.shows("Next run expected 2 Jan 2030, 01:30 UTC");
    assert!(!page.html.contains("Not expecting runs"));
    assert!(page.offers(STOP));
    job.pass(40 * MINUTE);
    open_until_it_shows(
        &mut job.browser,
        &staging,
        "Next run expected 2 Jan 2030, 02:30 UTC",
    )
    .await;
    assert_eq!(
        state(&job.browser.open("/projects/1/issues/2").await),
        "Open"
    );
}

#[tokio::test]
async fn nothing_waits_for_a_run_that_is_not_expected() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "0 5 * * *")]).await;
    job.sdk.check_in(&check_in("ok", &json!({}))).await;
    let page = open_until_it_shows(&mut job.browser, FIRST, STOP).await;
    let deadline = job.server.clock.now() + Duration::from_secs(5 * HOUR + MINUTE);
    job.until_waiting_for(deadline).await;
    job.browser.submit(&page, STOP, &[]).await;
    job.until_not_waiting_for(deadline).await;

    job.sdk.check_in(&check_in("ok", &json!({}))).await;
    job.until_waiting_for(deadline).await;
    let page = job.browser.open(FIRST).await;
    job.browser.submit(&page, DELETE, &[]).await;
    job.until_not_waiting_for(deadline).await;
}

impl Job {
    /// Returns once nothing in the server waits for `time`.
    async fn until_not_waiting_for(&self, time: jiff::Timestamp) {
        let wait = async {
            while self.server.clock.deadlines().contains(&time) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(wait).await;
    }
}

/// The first one was sent before anyone stopped it, so it says nothing about what comes after.
#[tokio::test]
async fn a_check_in_that_arrived_before_the_stop_does_not_start_it_again() {
    for schedule in [("crontab", "0 * * * *"), ("schedule", "interval")] {
        let mut job = Job::new().await;
        job.create(&[schedule]).await;
        job.call_in("ok").await;
        let main = Connection::open(job.server.data_dir().join("warder.sqlite3")).unwrap();
        let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON runs
            BEGIN SELECT raise(ABORT, 'refused by the test'); END";
        main.execute_batch(refuse).unwrap();
        job.sdk.check_in(&check_in("ok", &json!({}))).await;
        job.until_processing_failed().await;
        main.execute_batch("DROP TRIGGER refuse").unwrap();
        job.server.clock.advance(Duration::from_millis(500));
        let page = job.browser.open(FIRST).await;
        job.browser
            .submit(&page, STOP, &[])
            .await
            .shows("Not expecting runs");
        job.server.clock.advance(Duration::from_millis(500));
        job.until_recorded().await;
        let page = job.browser.open(FIRST).await;
        page.shows("Not expecting runs since");
        assert_eq!(page.html.matches(&badge("Succeeded")).count(), 2);
        job.call_in("ok").await;
        job.browser.open(FIRST).await.shows("Next run expected");
    }
}

#[tokio::test]
async fn the_page_names_who_stopped_it_also_once_they_have_left() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@hourly")]).await;
    job.call_in("ok").await;
    let email = "ben@example.com";
    let mut ben = join(&job.server, &mut job.browser, ("Ben", email), "admin").await;
    let page = ben.open(FIRST).await;
    ben.submit(&page, STOP, &[]).await.shows("Ben stopped it.");
    manage(&mut job.browser, email, "Remove Member", &[]).await;
    let page = job.browser.open(FIRST).await;
    page.shows("Ben (former Member) stopped it.");
}

#[tokio::test]
async fn deleting_one_removes_it_and_its_runs_and_keeps_its_issues_resolved() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@hourly"), ("name", "Nightly")])
        .await;
    for (environment, status) in [
        ("production", "error"),
        ("staging", "error"),
        ("test", "ok"),
    ] {
        let sent = json!({ "environment": environment });
        job.sdk.check_in(&check_in(status, &sent)).await;
    }
    job.until_recorded().await;
    let issue = job.browser.open("/projects/1/issues/2").await;
    job.browser.submit(&issue, "Mute forever", &[]).await;
    let page = job.browser.open(FIRST).await;
    assert!(!is_open(&page, DELETE));
    page.shows("Check-ins that the job still sends are ignored.");
    assert!(!page.html.contains("Your code will create it again"));
    job.pass(MINUTE);
    let list = job.browser.submit(&page, DELETE, &[]).await;
    list.shows("The Cron Monitor was deleted.");
    assert!(!list.html.contains("<b>Nightly</b>"));
    assert_eq!(job.browser.open(FIRST).await.status, 404);
    // Someone else may have deleted it already.
    for button in [DELETE, STOP, "Save name"] {
        let gone = job.browser.submit(&page, button, &[]).await;
        assert_eq!(gone.status, 404, "{button}");
    }

    let issue = job.browser.open(ISSUE).await;
    issue.shows("<h1>Nightly is failing in production</h1>");
    issue.shows("<b>1 failure</b>");
    issue.shows("Its Cron Monitor was deleted, so nothing will reopen it.");
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue), ["Resolved by Amira Khan", "New Issue"]);
    let said = issue.section("History").unwrap();
    assert!(
        said.contains("00:01 UTC · Its Cron Monitor was deleted"),
        "{said}"
    );
    let about = issue.section("Cron Monitor").unwrap();
    let expected =
        "Last failure A run failed · 1 Jan 2030, 00:00 UTC It was deleted, with its runs.";
    assert_eq!(about, expected);
    // Only open ones are resolved.
    let muted = job.browser.open("/projects/1/issues/2").await;
    assert_eq!(state(&muted), "Muted");

    // They are still in the lists, and people can still do something with them.
    let found = job
        .browser
        .open("/issues?state=resolved&q=nightly&environment=production")
        .await;
    let listed = &found.issues()[0];
    assert_eq!(listed.events, "1 failure");
    let preview = job.browser.open(&listed.link).await;
    assert_eq!(preview.section("Cron Monitor").unwrap(), expected);
    let opened = job.browser.submit(&issue, "Open again", &[]).await;
    assert_eq!(state(&opened), "Open");
    let resolved = job.browser.submit(&opened, "Resolve now", &[]).await;
    assert_eq!(state(&resolved), "Resolved");

    // Without a schedule, nothing is created. With one, it is another one, with Issues of its own.
    job.call_in("error").await;
    assert!(!job.browser.open(LIST).await.html.contains("<b>backup</b>"));
    job.send("error", json!({})).await;
    let page = job.page().await;
    assert_ne!(page.address, FIRST);
    assert_eq!(page.link("Open the Issue").unwrap(), "/projects/1/issues/3");
    page.shows("Your code will create it again");
    assert!(
        !page
            .html
            .contains("Check-ins that the job still sends are ignored.")
    );
    assert_eq!(state(&job.browser.open(ISSUE).await), "Resolved");
}

/// Otherwise it would open although nobody expects anything of the job.
#[tokio::test]
async fn when_the_time_of_a_mute_is_over_the_issue_of_a_stopped_or_deleted_one_is_resolved() {
    for (button, reason) in [
        (STOP, "Its runs are not expected for now"),
        (DELETE, "Its Cron Monitor was deleted"),
    ] {
        let mut job = Job::new().await;
        job.create(&[("crontab", "@hourly")]).await;
        job.call_in("error").await;
        let issue = job.browser.open(ISSUE).await;
        let until = [("until", "2030-01-01T00:30")];
        job.browser.submit(&issue, "Mute until then", &until).await;
        let page = job.browser.open(FIRST).await;
        job.browser.submit(&page, button, &[]).await;
        assert_eq!(state(&job.browser.open(ISSUE).await), "Muted");
        job.pass(30 * MINUTE);
        let is_over = "class=\"issue-state\">Resolved<";
        let issue = open_until_it_shows(&mut job.browser, ISSUE, is_over).await;
        let expected = ["Resolved by Warder", "Mute ended"];
        assert_eq!(history(&issue)[..2], expected);
        let said = issue.section("History").unwrap();
        assert!(said.contains(&format!("00:30 UTC · {reason}")), "{said}");
    }
}

#[tokio::test]
async fn the_next_page_of_a_list_still_has_the_issue_of_a_deleted_one() {
    let mut job = Job::new().await;
    job.create(&[("crontab", "@hourly")]).await;
    job.call_in("error").await;
    job.pass(MINUTE);
    for number in 0..50 {
        let title = format!("Issue {number}");
        let event = json!({ "message": title, "fingerprint": [title] });
        job.sdk.capture(&event_id(number), &event).await;
    }
    until_processed(&mut job.browser, &job.sdk, 1000).await;
    let first = job.browser.open("/issues?state=all").await;
    let page = job.browser.open(FIRST).await;
    job.browser.submit(&page, DELETE, &[]).await;
    let older = job.browser.open(&first.link("Older Issues").unwrap()).await;
    let titles = older.issues().into_iter().map(|issue| issue.title);
    let expected = ["Issue 0", "backup is failing in production"];
    assert_eq!(titles.collect::<Vec<_>>(), expected);
}
