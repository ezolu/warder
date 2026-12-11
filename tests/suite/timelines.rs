//! The timeline of the last 24 hours in the list of Cron Monitors, and the chart of how long the last runs took. Time
//! starts on 1 January 2030 at 00:00 UTC.

use serde_json::{Value, json};

use crate::support::{
    browser::Page,
    jobs::{End, Job, LIST, badge, check_in, crontab, runs},
    sdk::{event_id, open_until_it_shows},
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

fn id(number: usize) -> Value {
    json!({ "check_in_id": event_id(number) })
}

/// What the list says about one Environment.
#[derive(Debug)]
struct Lane {
    /// All of its text.
    text: String,
    /// The timeline in words, if there is one.
    described: Option<String>,
    /// What is drawn there: the name of each element with its class, from the left.
    marks: Vec<String>,
}

fn text(html: &str) -> String {
    let html = format!(">{html}");
    let texts = html.split('<').map(|it| it.split_once('>').unwrap().1);
    let text = texts.collect::<Vec<_>>().join(" ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The shapes in the first chart of `html`, without what is drawn behind them.
fn shapes(html: &str) -> Vec<String> {
    let shapes = html
        .split("class=\"run-")
        .skip(1)
        .zip(html.split("class=\"run-"));
    shapes
        .map(|(after, before)| {
            let name = before
                .rsplit('<')
                .next()
                .unwrap()
                .split(' ')
                .next()
                .unwrap();
            format!("{name} {}", after.split('"').next().unwrap())
        })
        .collect()
}

/// The row of the Cron Monitor `slug` in a list.
fn row<'a>(list: &'a Page, slug: &str) -> &'a str {
    let (_, row) = list
        .html
        .split_once(&format!("<b>{slug}</b>"))
        .unwrap_or_else(|| panic!("no {slug} in {}", list.html));
    row.split("</ul>").next().unwrap()
}

fn lane(list: &Page, slug: &str, environment: &str) -> Lane {
    let mut lanes = row(list, slug).split("<li>").skip(1);
    let name = format!(">{environment}</a>");
    let lane = lanes.find(|lane| lane.contains(&name));
    let lane = lane.unwrap_or_else(|| panic!("no {environment} in {}", row(list, slug)));
    let chart = lane.split_once("<svg").map(|(_, chart)| chart);
    let described = chart.map(|chart| {
        let (_, label) = chart.split_once("aria-label=\"").unwrap();
        label.split('"').next().unwrap().to_owned()
    });
    Lane {
        text: text(lane.split("<svg").next().unwrap()),
        described,
        marks: chart.map(shapes).unwrap_or_default(),
    }
}

impl Job {
    /// Whether the list of those with failures has this one.
    async fn is_failing(&mut self) -> bool {
        let failing = format!("{LIST}?only=failures");
        let failing = self.browser.open(&failing).await;
        assert_eq!(failing.status, 200);
        failing.html.contains("<b>backup</b>")
    }

    async fn list(&mut self) -> Page {
        self.until_recorded().await;
        self.browser.open(LIST).await
    }

    /// Lets time pass until the run that was expected last is missed.
    async fn miss(&mut self, count: usize) {
        self.pass(5 * MINUTE);
        let missed = format!("{count} missed");
        open_until_it_shows(&mut self.browser, LIST, &missed).await;
    }
}

#[tokio::test]
async fn the_list_has_every_kind_of_run_of_the_last_24_hours() {
    let mut job = Job::with(hourly()).await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    job.pass(HOUR);
    job.send("error", json!({})).await;
    job.until_recorded().await;
    // 02:00 is missed.
    job.pass(HOUR);
    job.miss(1).await;
    // 03:00 takes too long.
    job.pass(55 * MINUTE);
    job.send("in_progress", id(3)).await;
    job.until_recorded().await;
    job.pass(10 * MINUTE);
    open_until_it_shows(&mut job.browser, LIST, "1 took too long").await;
    // 04:00 is late, and 04:40 is extra.
    job.pass(50 * MINUTE);
    job.miss(2).await;
    job.pass(15 * MINUTE);
    job.send("ok", id(4)).await;
    job.until_recorded().await;
    job.pass(20 * MINUTE);
    job.send("ok", id(40)).await;
    job.until_recorded().await;
    job.pass(22 * MINUTE);
    job.send("in_progress", id(5)).await;

    let list = job.list().await;
    let shown = lane(&list, "backup", PRODUCTION);
    assert_eq!(
        shown.text,
        "production In progress 1 failed, 1 missed, 1 took too long, 1 in progress, 3 succeeded; \
        1 of them late, 1 extra Last failure 1 Jan 2030, 03:00 UTC"
    );
    assert_eq!(
        shown.described.unwrap(),
        "Runs of backup in production in the last 24 hours. \
        00:32 to 01:02 UTC: 1 failed. 01:32 to 02:02 UTC: 1 missed. 02:32 to 03:02 UTC: 1 took too long. \
        04:02 to 04:32 UTC: 1 succeeded; 1 of them late. 04:32 to 05:02 UTC: 1 in progress, 1 succeeded; \
        1 of them extra. All others succeeded on time."
    );
    // Each has a shape of its own, and a letter if it was late or extra.
    assert_eq!(
        shown.marks,
        [
            "rect succeeded",
            "line failed",
            "ellipse missed",
            "line too-long",
            "rect succeeded",
            "text timing",
            "circle in-progress",
            "text timing",
        ]
    );
    // The legend names them all.
    let (_, legend) = list.html.split_once("class=\"run-legend\"").unwrap();
    let legend = text(&format!("<p{}", legend.split("</ul>").next().unwrap()));
    assert_eq!(
        legend,
        "Succeeded Failed Missed Took too long In progress No result L Late E Extra"
    );
}

#[tokio::test]
async fn a_run_whose_end_warder_could_not_hear_has_a_shape_too() {
    let mut job = Job::with(hourly()).await;
    job.send("in_progress", id(1)).await;
    job.until_recorded().await;
    let mut job = job.down(End::Crash, 20 * MINUTE).await;
    let list = open_until_it_shows(&mut job.browser, LIST, "1 without a result").await;
    let shown = lane(&list, "backup", PRODUCTION);
    assert_eq!(shown.text, "production No result 1 without a result");
    assert_eq!(shown.marks, ["circle no-result"]);
    let page = job.page().await;
    assert_eq!(shapes(&page.html)[0], "circle no-result");
}

#[tokio::test]
async fn without_a_run_in_24_hours_it_says_when_the_last_was_and_the_next_is() {
    let mut job = Job::with(crontab("0 0 * * 2")).await;
    job.send("ok", json!({})).await;
    job.until_recorded().await;
    job.pass(24 * HOUR - 1);
    let list = job.list().await;
    let shown = lane(&list, "backup", PRODUCTION);
    assert_eq!(shown.text, "production Succeeded 1 succeeded");
    let only = "Runs of backup in production in the last 24 hours. All succeeded on time.";
    assert_eq!(shown.described.unwrap(), only);

    job.pass(1);
    let list = job.list().await;
    let shown = lane(&list, "backup", PRODUCTION);
    let words = "production Succeeded Last run 1 Jan 2030, 00:00 UTC. Next run expected 8 Jan 2030, 00:00 UTC.";
    assert_eq!((&shown.text[..], shown.described), (words, None));

    // Once nobody expects it any more, it says so.
    let page = job.page().await;
    job.browser.submit(&page, "Stop expecting runs", &[]).await;
    let list = job.list().await;
    assert_eq!(
        lane(&list, "backup", PRODUCTION).text,
        "production Waiting for the next Check-in Succeeded Last run 1 Jan 2030, 00:00 UTC."
    );
}

/// It started before the 24 hours, and failed in them.
#[tokio::test]
async fn a_failure_shows_even_if_its_run_started_earlier() {
    let mut config = crontab("0 0 * * 2");
    config["max_runtime"] = (30 * 60).into();
    let mut job = Job::with(config).await;
    job.send("in_progress", id(1)).await;
    job.until_recorded().await;
    job.pass(29 * HOUR);
    let list = job.list().await;
    let shown = lane(&list, "backup", PRODUCTION);
    assert!(shown.described.is_none(), "{shown:?}");
    assert!(!job.is_failing().await);

    job.pass(HOUR);
    let list = open_until_it_shows(&mut job.browser, LIST, "1 took too long").await;
    assert!(job.is_failing().await);
    let shown = lane(&list, "backup", PRODUCTION);
    let words = "production Took too long 1 took too long Last failure 1 Jan 2030, 00:00 UTC";
    assert_eq!(shown.text, words);
    assert_eq!(
        shown.described.unwrap(),
        "Runs of backup in production in the last 24 hours. \
        06:00 to 06:30 UTC, with 1 that started earlier: 1 took too long."
    );
    assert_eq!(shown.marks, ["line too-long"]);
    job.pass(24 * HOUR);
    let list = job.list().await;
    assert!(lane(&list, "backup", PRODUCTION).described.is_none());
    assert!(!job.is_failing().await);
}

/// The most that is drawn of it is one shape for each half hour.
#[tokio::test]
async fn one_failure_among_the_runs_of_every_minute_stands_out() {
    let mut job =
        Job::with(json!({ "schedule": { "type": "interval", "value": 1, "unit": "day" } })).await;
    for minute in 0..24 * 60 {
        let status = if minute == 615 { "error" } else { "ok" };
        job.send(status, json!({})).await;
        job.pass(MINUTE);
    }
    let list = job.list().await;
    let shown = lane(&list, "backup", PRODUCTION);
    let words = "production Succeeded 1 failed, 1,438 succeeded Last failure 1 Jan 2030, 10:15 UTC";
    assert_eq!(shown.text, words);
    assert_eq!(
        shown.described.unwrap(),
        "Runs of backup in production in the last 24 hours. \
        10:00 to 10:30 UTC: 1 failed, 29 succeeded. All others succeeded on time."
    );
    assert_eq!(
        shown.marks,
        ["rect succeeded", "line failed", "rect succeeded"]
    );

    // It is far down in the table of runs, and the link leads there.
    let failure = list.link("1 Jan 2030, 10:15 UTC").unwrap();
    let page = job.browser.open(&failure).await;
    assert_eq!(runs(&page, PRODUCTION)[0], "10:15 Failed Not reported");
    assert!(!page.html.contains("How long the last"));
    let back = job
        .browser
        .open(&page.link("Back to the last runs").unwrap())
        .await;
    assert_eq!(runs(&back, PRODUCTION)[0], "23:59 Succeeded Not reported");
    let chart = back.section("How long the last 30 runs took").unwrap();
    let words =
        "In the last 24 hours: 1 failed, 1,438 succeeded. Last failure 1 Jan 2030, 10:15 UTC";
    assert!(chart.ends_with(words), "{chart}");
    assert_eq!(back.link("1 Jan 2030, 10:15 UTC").unwrap(), failure);
}

/// However many there are, whichever page is open.
#[tokio::test]
async fn no_failure_is_hidden_by_a_limit_of_the_list() {
    let mut job = Job::with(crontab("@daily")).await;
    let send = async |job: &Job, slug: &str, environment: &str, status: &str| {
        let sent = json!({
            "monitor_slug": slug, "environment": environment, "monitor_config": crontab("@daily"),
        });
        job.sdk.check_in(&check_in(status, &sent)).await;
    };
    for number in 0..55 {
        send(&job, &format!("job-{number:02}"), PRODUCTION, "ok").await;
    }
    for number in 0..9 {
        let environment = format!("e{number}");
        send(
            &job,
            "job-00",
            &environment,
            if number == 8 { "error" } else { "ok" },
        )
        .await;
        send(&job, "job-54", &environment, "error").await;
    }
    let failing = format!("{LIST}?only=failures");
    open_until_it_shows(&mut job.browser, &failing, "4 with failures").await;
    let list = job.browser.open(LIST).await;
    list.shows(">All (55)</a>");
    assert!(!list.html.contains("job-54"));
    // The one that failed is shown instead of one that did not.
    let names = |row: &str| {
        let names = row
            .split("<li>")
            .skip(1)
            .map(|lane| text(&format!("<li>{lane}")));
        let names = names.map(|lane| lane.split(' ').next().unwrap().to_owned());
        names.collect::<Vec<_>>()
    };
    assert_eq!(
        names(row(&list, "job-00")),
        ["e0", "e1", "e2", "e3", "e8", "5"]
    );
    assert!(text(row(&list, "job-00")).ends_with("5 more Environments"));

    let failing = job
        .browser
        .open(&list.link("With failures (2)").unwrap())
        .await;
    assert_eq!(
        failing.html.matches("class=\"cron-environments\"").count(),
        2
    );
    let last = text(row(&failing, "job-54"));
    assert!(
        last.ends_with("5 more Environments 4 with failures"),
        "{last}"
    );
    // Its page has them all, and marks them.
    let page = job
        .browser
        .open(&failing.link("<b>job-54</b>").unwrap())
        .await;
    assert_eq!(page.html.matches("Failures</span>e").count(), 9);
    assert!(!page.html.contains("Failures</span>production"));
}

#[tokio::test]
async fn the_list_of_those_with_failures_can_be_empty_and_has_pages() {
    let mut job = Job::new().await;
    job.send("ok", json!({})).await;
    let list = job.list().await;
    let none = job
        .browser
        .open(&list.link("With failures (0)").unwrap())
        .await;
    none.shows("No failures in the last 24 hours");
    for number in 0..51 {
        let sent = json!({
            "monitor_slug": format!("job-{number:02}"), "monitor_config": crontab("@daily"),
        });
        job.sdk.check_in(&check_in("error", &sent)).await;
    }
    let list = open_until_it_shows(&mut job.browser, LIST, "With failures (51)").await;
    let failing = job
        .browser
        .open(&list.link("With failures (51)").unwrap())
        .await;
    assert!(!failing.html.contains("job-50"));
    let more = job
        .browser
        .open(&failing.link("More Cron Monitors").unwrap())
        .await;
    more.shows("<b>job-50</b>");
    assert_eq!(more.html.matches("class=\"cron-environments\"").count(), 1);
}

/// What the page says about how long the last runs took, and how high each bar is, from the oldest.
fn durations(page: &Page, title: &str) -> (String, Vec<f64>) {
    let said = page
        .section(title)
        .unwrap_or_else(|| panic!("no {title:?} in {}", page.html));
    let bars = page.html.split("class=\"duration\"").skip(1);
    let heights = bars.map(|bar| {
        let place = |name: &str| {
            let (_, place) = bar.split_once(&format!(" {name}=\"")).unwrap();
            place.split('"').next().unwrap().parse::<f64>().unwrap()
        };
        place("y1") - place("y2")
    });
    (said, heights.collect())
}

#[tokio::test]
async fn the_chart_shows_a_job_getting_slower_against_its_limit() {
    let mut job = Job::with(hourly()).await;
    for run in 0..31 {
        // The first is not among the last 30.
        let minutes = match run {
            0 => 9,
            1..21 => 3,
            _ => 6,
        };
        job.send("in_progress", id(run + 1)).await;
        job.pass(minutes * MINUTE);
        job.send("ok", id(run + 1)).await;
        job.pass(HOUR - minutes * MINUTE);
    }
    let page = job.page().await;
    let (said, bars) = durations(&page, "How long the last 30 runs took");
    for sentence in [
        "The limit is 10 min, and the longest took 6 min.",
        "The last 10 typically took 6 min, and those before them 3 min.",
        "Limit 10 min",
    ] {
        assert!(said.contains(sentence), "{said}");
    }
    let expected = [[48.0; 20].as_slice(), &[96.0; 10]].concat();
    assert_eq!(bars, expected);
    assert_eq!(shapes(&page.html)[..30], ["rect succeeded"; 30]);
}

/// Bars beside a limit that is far above would all look the same, and so would those beside one run that hung.
#[tokio::test]
async fn the_chart_fits_runs_that_are_far_from_the_limit() {
    let mut job = Job::with(crontab("0 * * * *")).await;
    for seconds in [2, 4] {
        job.send("ok", json!({ "duration": seconds })).await;
        job.until_recorded().await;
        job.pass(HOUR);
    }
    let page = job.page().await;
    let (said, bars) = durations(&page, "How long the last 2 runs took");
    let far = "The limit is 30 min, far above this chart. The longest took 4 s.";
    assert!(said.contains(far), "{said}");
    assert!(
        said.contains("Longest 4 s") && !said.contains("Limit 30 min"),
        "{said}"
    );
    assert_eq!(bars, [80.0, 160.0]);

    job.send("in_progress", id(1)).await;
    job.until_recorded().await;
    job.pass(30 * HOUR);
    let address = format!("{LIST}/1");
    let page = open_until_it_shows(&mut job.browser, &address, &badge("Took too long")).await;
    let title = page.html.split_once("id=\"durations\">").unwrap().1;
    let title = title.split('<').next().unwrap().to_owned();
    let (said, bars) = durations(&page, &title);
    assert!(said.contains("and the longest took 1 d 6 h."), "{said}");
    assert!(
        said.contains("Bars that reach the top took longer than 1 h 30 min."),
        "{said}"
    );
    // Those that were missed since then have none.
    assert_eq!(bars.len(), 1, "{bars:?}");
    assert_eq!(bars[0], 172.0);
}

/// A screen reader reads it out in one go.
#[tokio::test]
async fn a_timeline_full_of_failures_is_described_by_its_last_ones() {
    let mut job = Job::with(hourly()).await;
    for _ in 0..12 {
        job.send("error", json!({})).await;
        job.pass(HOUR);
    }
    let list = job.list().await;
    let shown = lane(&list, "backup", PRODUCTION);
    assert!(shown.text.contains("12 failed"), "{shown:?}");
    assert_eq!(shown.marks, ["line failed"; 12]);
    let described = shown.described.unwrap();
    let start = "Runs of backup in production in the last 24 hours. The last 10 half hours with anything out of the ordinary, \
        of 12: \
        02:00 to 02:30 UTC: 1 failed. 03:00 to 03:30";
    assert!(described.starts_with(start), "{described}");
    assert!(
        described.ends_with("11:00 to 11:30 UTC: 1 failed."),
        "{described}"
    );
}
