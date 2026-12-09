//! The Issues of Cron Monitors: when one opens, resolves and opens again, and that it is an Issue like any other. Time
//! starts on 1 January 2030 at 00:00 UTC.

use serde_json::{Value, json};

use crate::support::{
    browser::Page,
    jobs::{Job, check_in, crontab, runs},
    sdk::{event_id, open_until_it_shows, until_processed},
    shop::{history, state},
};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// The page of the first Issue.
const ISSUE: &str = "/projects/1/issues/1";
const TITLE: &str = "backup is failing in production";

/// The settings of a job that runs every hour, may start 5 minutes late and take 10. So many failures in a row open an
/// Issue, and so many successes resolve it.
fn hourly(failures: u32, successes: u32) -> Value {
    let mut config = crontab("0 * * * *");
    config["checkin_margin"] = 5.into();
    config["max_runtime"] = 10.into();
    config["failure_issue_threshold"] = failures.into();
    config["recovery_threshold"] = successes.into();
    config
}

impl Job {
    /// Reports the results of so many runs, each an hour after the one before.
    async fn report(&mut self, results: &[&str]) {
        for result in results {
            self.pass(HOUR);
            self.send(result, json!({})).await;
            self.until_recorded().await;
        }
    }

    /// What has become of its Issue, or nothing if it has none.
    async fn issue_state(&mut self) -> Option<String> {
        let page = self.browser.open(ISSUE).await;
        (page.status == 200).then(|| state(&page))
    }

    async fn press(&mut self, button: &str, fields: &[(&str, &str)]) -> Page {
        let issue = self.browser.open(ISSUE).await;
        let pressed = self.browser.submit(&issue, button, fields).await;
        assert_eq!((pressed.status, pressed.address.as_str()), (200, ISSUE));
        pressed
    }
}

#[tokio::test]
async fn so_many_failures_in_a_row_open_an_issue_and_so_many_successes_resolve_it() {
    let mut job = Job::with(hourly(3, 2)).await;
    job.report(&["ok", "error", "error", "ok", "error", "error"])
        .await;
    assert_eq!(job.issue_state().await, None);
    job.report(&["error"]).await;
    let issue = job.browser.open(ISSUE).await;
    issue.shows(&format!("<h1>{TITLE}</h1>"));
    // All three that opened it count.
    issue.shows("<b>3 failures</b>");
    issue.shows("First seen 1 Jan 2030, 05:00 UTC · Last seen 1 Jan 2030, 07:00 UTC");
    assert_eq!(
        (&state(&issue)[..], history(&issue)),
        ("Open", vec!["New Issue".to_owned()])
    );

    job.report(&["ok", "error", "ok"]).await;
    assert_eq!(job.issue_state().await.unwrap(), "Open");
    job.report(&["ok"]).await;
    let issue = job.browser.open(ISSUE).await;
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue), ["Resolved by Warder", "New Issue"]);
    let said = issue.section("History").unwrap();
    assert!(
        said.contains("by Warder 1 Jan 2030, 11:00 UTC · The job is well again"),
        "{said}"
    );

    // The same Issue opens again, but not before there are as many as at first.
    job.report(&["error", "error"]).await;
    let issue = job.browser.open(ISSUE).await;
    assert_eq!(state(&issue), "Resolved");
    issue.shows("The next failure will reopen it.");
    job.report(&["error"]).await;
    let issue = job.browser.open(ISSUE).await;
    issue.shows("<b>7 failures</b>");
    let expected = ["Regression", "Resolved by Warder", "New Issue"];
    assert_eq!(
        (&state(&issue)[..], history(&issue)),
        ("Open", expected.map(str::to_owned).to_vec())
    );
    assert_eq!(
        job.browser.open("/issues?state=all").await.issues().len(),
        1
    );
}

/// What the page of an Issue says about its job.
fn about(page: &Page) -> String {
    page.section("Cron Monitor").unwrap()
}

fn titles(page: &Page) -> Vec<String> {
    page.issues().into_iter().map(|issue| issue.title).collect()
}

#[tokio::test]
async fn missed_runs_and_those_that_take_too_long_are_failures() {
    let mut job = Job::with(hourly(1, 1)).await;
    job.report(&["ok"]).await;
    job.pass(HOUR + 5 * MINUTE);
    let issue = open_until_it_shows(&mut job.browser, ISSUE, TITLE).await;
    let missed = "Job backup Environment production Last failure A run was missed · \
        1 Jan 2030, 02:05 UTC Runs in production";
    assert_eq!(about(&issue), missed);
    let said = issue.section("History").unwrap();
    assert_eq!(said, "New Issue 1 Jan 2030, 02:05 UTC · A run was missed");
    issue.shows("The next success will resolve it.");

    // The same run starts late, and fails. That is still one failure.
    job.pass(MINUTE);
    job.send("in_progress", json!({})).await;
    job.pass(MINUTE);
    job.send("error", json!({})).await;
    job.until_recorded().await;
    let issue = job.browser.open(ISSUE).await;
    issue.shows("<b>1 failure</b>");
    assert!(about(&issue).contains("A run failed · 1 Jan 2030, 02:07 UTC"));

    job.pass(53 * MINUTE);
    job.send("in_progress", json!({})).await;
    job.until_recorded().await;
    job.pass(10 * MINUTE);
    let issue = open_until_it_shows(&mut job.browser, ISSUE, "<b>2 failures</b>").await;
    assert!(about(&issue).contains("A run took too long · 1 Jan 2030, 03:10 UTC"));
    // It stays a failure, however it ends.
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    assert_eq!(job.issue_state().await.unwrap(), "Open");

    // One that was missed and then succeeds is a success.
    job.pass(55 * MINUTE);
    open_until_it_shows(&mut job.browser, ISSUE, "<b>3 failures</b>").await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    assert_eq!(job.issue_state().await.unwrap(), "Resolved");
}

#[tokio::test]
async fn a_run_that_is_missed_and_then_fails_is_one_failure_in_a_row() {
    let mut job = Job::with(hourly(2, 1)).await;
    job.report(&["ok"]).await;
    job.pass(HOUR + 6 * MINUTE);
    job.send("error", json!({})).await;
    job.until_recorded().await;
    let judged = ["ok 01:00:00", "missed 02:05:00", "error 02:06:00"];
    assert_eq!(job.judgements(), judged);
    assert_eq!(job.issue_state().await, None);
    job.pass(54 * MINUTE);
    job.send("error", json!({})).await;
    job.until_recorded().await;
    let issue = job.browser.open(ISSUE).await;
    issue.shows("<b>2 failures</b>");
    issue.shows("First seen 1 Jan 2030, 02:05 UTC · Last seen 1 Jan 2030, 03:00 UTC");
}

#[tokio::test]
async fn each_environment_has_its_own_issue_which_leads_to_its_runs_and_back() {
    const STAGING: &str = "/projects/1/issues/2";
    let staging = || json!({ "environment": "staging" });
    let mut job = Job::with(hourly(1, 1)).await;
    job.send("error", json!({})).await;
    job.send("error", staging()).await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    assert_eq!(job.issue_state().await.unwrap(), "Resolved");
    let issue = job.browser.open(STAGING).await;
    issue.shows("<h1>backup is failing in staging</h1>");
    assert_eq!(state(&issue), "Open");

    let page = job
        .browser
        .open(&issue.link("Runs in staging").unwrap())
        .await;
    assert_eq!(runs(&page, "staging"), ["00:00 Failed Not reported"]);
    page.shows("The Issue of this job in staging is open.");
    assert_eq!(page.link("Open the Issue").unwrap(), STAGING);
    let page = job.browser.open(&page.link("production").unwrap()).await;
    page.shows("The Issue of this job in production is resolved.");
    assert_eq!(page.link("Open the Issue").unwrap(), ISSUE);

    job.send("ok", staging()).await;
    job.until_recorded().await;
    assert_eq!(state(&job.browser.open(STAGING).await), "Resolved");
}

#[tokio::test]
async fn if_someone_resolves_it_while_the_job_still_fails_the_next_failure_reopens_it() {
    let mut job = Job::with(hourly(2, 2)).await;
    // The Project has a Release, which says nothing about its jobs.
    let event = json!({ "message": "It broke", "release": "1.0.0" });
    job.sdk.capture(&event_id(1), &event).await;
    open_until_it_shows(&mut job.browser, ISSUE, "It broke").await;
    job.report(&["error", "error", "error"]).await;
    let address = "/projects/1/issues/2";
    let issue = job.browser.open(address).await;
    for button in ["Resolve in next Release", "Resolve in this Release"] {
        assert!(!issue.offers(button), "{button}");
    }
    let resolved = job.browser.submit(&issue, "Resolve now", &[]).await;
    assert_eq!(state(&resolved), "Resolved");
    resolved.shows("The next failure will reopen it.");
    job.report(&["error"]).await;
    let issue = job.browser.open(address).await;
    assert_eq!(state(&issue), "Open");
    let expected = ["Regression", "Resolved by Amira Khan", "New Issue"];
    assert_eq!(history(&issue), expected);

    // If the job is well meanwhile, it takes as many as at first.
    job.browser.submit(&issue, "Resolve now", &[]).await;
    job.report(&["ok", "error"]).await;
    assert_eq!(state(&job.browser.open(address).await), "Resolved");
    job.report(&["error"]).await;
    assert_eq!(state(&job.browser.open(address).await), "Open");
}

#[tokio::test]
async fn a_muted_issue_stays_muted_whether_the_job_fails_or_succeeds() {
    let mut job = Job::with(hourly(1, 1)).await;
    job.report(&["error"]).await;
    let muted = job.press("Mute forever", &[]).await;
    job.report(&["error", "ok", "error", "ok"]).await;
    let issue = job.browser.open(ISSUE).await;
    assert_eq!(state(&issue), "Muted");
    assert_eq!(history(&issue), history(&muted));
    issue.shows("<b>3 failures</b>");
    let opened = job.press("End Mute", &[]).await;
    assert_eq!(state(&opened), "Open");
    job.report(&["ok"]).await;
    assert_eq!(job.issue_state().await.unwrap(), "Resolved");
}

#[tokio::test]
async fn a_mute_until_a_volume_counts_failures() {
    let mut job = Job::with(hourly(1, 1)).await;
    job.report(&["error"]).await;
    let fields = [("events", "2"), ("within", "86400")];
    let muted = job.press("Mute until that many", &fields).await;
    muted.shows("It is muted until 2 runs fail within 1 day.");
    job.report(&["ok", "error"]).await;
    assert_eq!(job.issue_state().await.unwrap(), "Muted");
    job.report(&["error"]).await;
    let issue = job.browser.open(ISSUE).await;
    assert_eq!(state(&issue), "Open");
    let set = "Muted until 2 runs fail within 1 day by Amira Khan";
    assert_eq!(history(&issue), ["Mute ended", set, "New Issue"]);
    let said = issue.section("History").unwrap();
    assert!(
        said.contains("UTC · 2 runs failed within 1 day Muted"),
        "{said}"
    );
}

#[tokio::test]
async fn when_the_time_of_a_mute_is_over_the_issue_opens_only_if_the_job_is_not_well() {
    for (last, becomes, ended) in [
        ("error", "Open", &["Mute ended"][..]),
        ("ok", "Resolved", &["Resolved by Warder", "Mute ended"]),
    ] {
        let mut job = Job::with(hourly(1, 1)).await;
        job.report(&["error"]).await;
        let until = [("until", "2030-01-01T04:00")];
        job.press("Mute until then", &until).await;
        job.report(&["ok", last]).await;
        assert_eq!(job.issue_state().await.unwrap(), "Muted");
        job.pass(HOUR);
        let is_over = format!("class=\"issue-state\">{becomes}<");
        let issue = open_until_it_shows(&mut job.browser, ISSUE, &is_over).await;
        let set = "Muted until 1 Jan 2030, 04:00 UTC by Amira Khan";
        let expected: Vec<_> = ended.iter().copied().chain([set, "New Issue"]).collect();
        assert_eq!(history(&issue), expected);
    }
}

#[tokio::test]
async fn it_is_in_the_lists_with_its_preview_and_can_be_found_and_labelled() {
    let mut job = Job::with(hourly(2, 1)).await;
    let event = json!({ "message": "It broke", "release": "1.0.0", "environment": "staging" });
    job.sdk.capture(&event_id(1), &event).await;
    open_until_it_shows(&mut job.browser, ISSUE, "It broke").await;
    job.report(&["error", "error", "error"]).await;
    for (asked, is_found) in [
        ("", true),
        ("?q=backup", true),
        ("?q=\"failing in production\"", true),
        ("?environment=production", true),
        ("?q=backup&environment=production", true),
        ("?environment=staging", false),
        ("?release=1.0.0", false),
        ("?state=resolved", false),
    ] {
        for list in ["/issues", "/projects/1/issues"] {
            let found = job.browser.open(&format!("{list}{asked}")).await;
            assert_eq!(found.status, 200);
            let is_listed = titles(&found).iter().any(|title| title == TITLE);
            assert_eq!(is_listed, is_found, "{list}{asked}");
        }
    }
    let list = job.browser.open("/issues").await;
    // The filter offers its Environment, from which no Event came.
    list.shows("value=\"production\"");
    let listed = &list.issues()[0];
    assert_eq!(
        (&listed.title[..], &listed.events[..], &listed.project[..]),
        (TITLE, "3 failures", "Shop")
    );
    assert_eq!(listed.hours[20..], [0, 100, 100, 100]);
    let described =
        "Failures in each of 24 hours, up to 1 Jan 2030, 03:00 UTC: 3 in all, at most 1 in an hour";
    assert_eq!(listed.described, described);

    let preview = job.browser.open(&listed.link).await;
    assert!(about(&preview).contains("Last failure A run failed · 1 Jan 2030, 03:00 UTC"));
    assert!(preview.link("Runs in production").is_some());
    let labelled = job
        .browser
        .submit(&preview, "Add Label", &[("name", "Ops")])
        .await;
    assert_eq!(labelled.labels(), ["Ops"]);
    job.report(&["error"]).await;
    let with_label = job.browser.open("/issues?label=1").await;
    assert_eq!(titles(&with_label), [TITLE]);

    // Together with others, it is left out of what is about Releases.
    let list = job.browser.open("/issues").await;
    let both = [TITLE, "It broke"];
    let button = "Resolve selected in next Release";
    let done = job.browser.act_on(&list, &both, button, &[]).await;
    done.shows("1 Issue will be resolved in the next Release");
    done.shows("1 Issue of a Cron Monitor has no Releases, and was skipped");
    let done = job
        .browser
        .act_on(&done, &[TITLE], "Resolve selected", &[])
        .await;
    done.shows("1 Issue was resolved");
    assert_eq!(titles(&done), ["It broke"]);
}

/// The count of a figure of the Dashboard for all Projects, and the titles in the list that it opens.
async fn figure(job: &mut Job, what: &str) -> (String, Vec<String>) {
    let page = job.browser.open("/").await;
    let mut links = page.tags().into_iter();
    let figure = links.find(|tag| {
        tag.attributes
            .get("data-figure")
            .is_some_and(|it| it == what)
    });
    let link = &figure.unwrap().attributes["href"];
    let (_, count) = page
        .html
        .split_once(&format!("data-figure=\"{what}\""))
        .unwrap();
    let count = count
        .split_once("<b>")
        .unwrap()
        .1
        .split('<')
        .next()
        .unwrap();
    (count.to_owned(), titles(&job.browser.open(link).await))
}

#[tokio::test]
async fn the_dashboard_counts_it_as_new_and_regressed_but_its_failures_are_no_events() {
    let mut job = Job::with(hourly(2, 1)).await;
    job.report(&["error", "error"]).await;
    let with = |count: &str, titles: &[&str]| {
        let titles = titles.iter().map(|&title| title.to_owned());
        (count.to_owned(), titles.collect::<Vec<_>>())
    };
    assert_eq!(figure(&mut job, "new").await, with("1", &[TITLE]));
    assert_eq!(figure(&mut job, "regressed").await, with("0", &[]));
    assert_eq!(figure(&mut job, "events").await, with("0", &[]));
    let event = json!({ "message": "It broke", "timestamp": "2030-01-01T02:00:00Z" });
    job.sdk.capture(&event_id(1), &event).await;
    open_until_it_shows(&mut job.browser, "/issues", "It broke").await;
    job.report(&["ok", "error", "error"]).await;
    assert_eq!(figure(&mut job, "regressed").await, with("1", &[TITLE]));
    assert_eq!(figure(&mut job, "events").await, with("1", &["It broke"]));
    assert_eq!(
        figure(&mut job, "new").await,
        with("2", &[TITLE, "It broke"])
    );
    let dashboard = job.browser.open("/").await;
    let regressions = dashboard.section("Recent Regressions").unwrap();
    assert_eq!(regressions, format!("{TITLE} Shop · 1 Jan 2030, 05:00 UTC"));
}

#[tokio::test]
async fn the_next_page_of_a_list_still_has_it_if_the_job_fails_again_meanwhile() {
    let mut job = Job::with(hourly(1, 1)).await;
    job.report(&["error"]).await;
    job.pass(MINUTE);
    for number in 0..50 {
        let title = format!("Issue {number}");
        let event = json!({ "message": title, "fingerprint": [title] });
        job.sdk.capture(&event_id(number), &event).await;
    }
    until_processed(&mut job.browser, &job.sdk, 1000).await;
    let first = job.browser.open("/issues").await;
    assert!(!titles(&first).contains(&TITLE.to_owned()));
    job.pass(HOUR - MINUTE);
    for (slug, environment) in [
        ("backup", "production"),
        ("backup", "staging"),
        ("report", "eu"),
    ] {
        let more = json!({ "environment": environment, "monitor_config": hourly(1, 1) });
        let mut sent = check_in("error", &more);
        sent["monitor_slug"] = slug.into();
        job.sdk.check_in(&sent).await;
    }
    job.report(&["error"]).await;
    let now = job.browser.open("/issues").await;
    assert_eq!(titles(&now)[0], TITLE);
    let older = job.browser.open(&first.link("Older Issues").unwrap()).await;
    assert_eq!(titles(&older), ["Issue 0", TITLE]);
}
