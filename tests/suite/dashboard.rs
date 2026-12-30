//! The Dashboard: what it counts, over which time, and the lists that its figures open.

use std::{collections::BTreeMap, fs, time::Duration};

use serde_json::json;

use crate::support::{
    browser::{Browser, Figure, Page},
    people::{join, set_up},
    sdk::{START, Sdk, create_project, event_id, open_until},
    server::TestServer,
    soon,
};

const HOUR: Duration = Duration::from_hours(1);

/// An Organisation with the Projects Shop, Till and Quiet, of which the last never sends anything.
struct Acme {
    server: TestServer,
    browser: Browser,
    sdks: BTreeMap<&'static str, Sdk>,
    sent: usize,
}

impl Acme {
    async fn open() -> Self {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let mut sdks = BTreeMap::new();
        for name in ["Shop", "Till", "Quiet"] {
            sdks.insert(name, Sdk::new(&create_project(&mut browser, name).await));
        }
        Self {
            server,
            browser,
            sdks,
            sent: 0,
        }
    }

    /// Sends an Event of the Issue called `title`, which happened so many minutes after the server's start.
    async fn send(&mut self, project: &str, title: &str, minutes: i32) {
        self.sent += 1;
        let event = json!({
            "message": title,
            "fingerprint": [title],
            "timestamp": START + f64::from(minutes) * 60.0,
            "tags": { "sent": self.sent },
        });
        self.sdks[project]
            .capture(&event_id(self.sent), &event)
            .await;
    }

    /// Returns once the last Event is processed, and so are those of its Project before it.
    async fn until_processed(&mut self) -> Page {
        let found = format!("/issues?state=all&q=sent:{}", self.sent);
        open_until(&mut self.browser, &found, "Issue", |page| {
            !page.issues().is_empty()
        })
        .await
    }

    async fn send_and_wait(&mut self, project: &str, title: &str, minutes: i32) {
        self.send(project, title, minutes).await;
        self.until_processed().await;
    }

    /// Presses `button` beside the Issue called `title`.
    async fn press(&mut self, title: &str, button: &str) {
        let list = format!("/issues?state=all&q=\"{title}\"");
        let list = self.browser.open(&list).await;
        let preview = self.browser.open(&list.issues()[0].link).await;
        let pressed = self.browser.submit(&preview, button, &[]).await;
        assert_eq!(pressed.status, 200);
    }

    /// The new Issues, the Regressed Issues and the Events of `whose` Project, or of all.
    #[track_caller]
    fn figures(&self, page: &Page, whose: &str) -> [Figure; 3] {
        ["new", "regressed", "events"].map(|what| figure(page, whose, what))
    }

    /// Checks the new Issues, the Regressed Issues and the Events that the Dashboard at `address` counts, as
    /// [`Self::figures`] has them. Each is how many there are, and the titles in the list that this opens, by name.
    async fn check(&mut self, address: &str, whose: &str, expected: [(&str, &[&str]); 3]) {
        let page = self.browser.open(address).await;
        page.shows_heading("Dashboard");
        for (figure, (count, titles)) in self.figures(&page, whose).into_iter().zip(expected) {
            assert_eq!(figure.count, count, "{whose}: {}", figure.link);
            let listed = all_titles(&mut self.browser, &figure.link).await;
            assert_eq!(listed, titles, "{whose}: {}", figure.link);
        }
    }
}

/// The figure `what` of the Project called `whose`, or of all together if that is "All Projects".
#[track_caller]
fn figure(page: &Page, whose: &str, what: &str) -> Figure {
    let project = (whose != "All Projects").then_some(whose);
    let mut figures = page.figures().into_iter();
    let figure = figures.find(|it| it.project.as_deref() == project && it.what == what);
    figure.unwrap_or_else(|| panic!("nothing of {whose} in {page}"))
}

/// The titles on all pages of the list at `address`, by name.
async fn all_titles(browser: &mut Browser, address: &str) -> Vec<String> {
    let mut page = browser.open(address).await;
    let mut titles = Vec::new();
    loop {
        assert_eq!(page.status, 200, "{address}");
        titles.extend(page.issues().into_iter().map(|issue| issue.title));
        let Some(older) = page.link("Older Issues") else {
            titles.sort();
            return titles;
        };
        page = browser.open(&older).await;
    }
}

#[tokio::test]
async fn every_figure_opens_exactly_the_issues_it_counts() {
    let mut acme = Acme::open().await;
    // The last 24 hours start at 01:00 of the day before.
    acme.send("Till", "Long ago", -3 * 24 * 60).await;
    acme.send("Till", "Goes on", -23 * 60 - 1).await;
    acme.send("Till", "Goes on", -23 * 60).await;
    acme.send("Till", "First", -23 * 60).await;
    acme.send_and_wait("Till", "Before", -23 * 60 - 1).await;
    acme.send("Shop", "Not paid", -30).await;
    acme.send("Shop", "Not paid", -10).await;
    acme.send_and_wait("Shop", "Closed", 0).await;

    let shop = [
        ("2", &["Closed", "Not paid"][..]),
        ("0", &[]),
        ("3", &["Closed", "Not paid"]),
    ];
    acme.check("/", "Shop", shop).await;
    let till = [
        ("1", &["First"][..]),
        ("0", &[]),
        ("2", &["First", "Goes on"]),
    ];
    acme.check("/", "Till", till).await;
    let all = [
        ("3", &["Closed", "First", "Not paid"][..]),
        ("0", &[]),
        ("5", &["Closed", "First", "Goes on", "Not paid"]),
    ];
    acme.check("/", "All Projects", all).await;

    // Whatever becomes of an Issue, it was new and had its Events.
    acme.press("Not paid", "Resolve now").await;
    acme.press("Closed", "Mute forever").await;
    acme.check("/", "Shop", shop).await;
}

#[tokio::test]
async fn a_regressed_issue_counts_once_however_many_regressions_it_had() {
    let mut acme = Acme::open().await;
    acme.send_and_wait("Shop", "Not paid", -60).await;
    acme.send_and_wait("Shop", "Closed", -60).await;
    for _ in 0..3 {
        acme.press("Not paid", "Resolve now").await;
        acme.server.clock.advance(Duration::from_mins(50));
        acme.send_and_wait("Shop", "Not paid", 10_000).await;
    }
    let one = [
        ("2", &["Closed", "Not paid"][..]),
        ("1", &["Not paid"]),
        ("5", &["Closed", "Not paid"]),
    ];
    acme.check("/", "Shop", one).await;
    acme.check("/", "All Projects", one).await;
    let till = [("0", &[][..]), ("0", &[]), ("0", &[])];
    acme.check("/", "Till", till).await;
    let dashboard = acme.browser.open("/").await;
    let regressions = dashboard.section("Recent Regressions").unwrap();
    assert_eq!(regressions, "Not paid Shop · 1 Jan 2030, 02:30 UTC");
    // The last of them leaves the 24 hours as the hours of the clock do.
    acme.server.clock.advance(23 * HOUR);
    let dashboard = acme.browser.open("/").await;
    assert_eq!(figure(&dashboard, "Shop", "regressed").count, "1");
    acme.server.clock.advance(HOUR);
    let dashboard = acme.browser.open("/").await;
    assert_eq!(figure(&dashboard, "Shop", "regressed").count, "0");
    let regressions = dashboard.section("Recent Regressions").unwrap();
    assert_eq!(regressions, "No Regressions in the last 24 hours.");
}

#[tokio::test]
async fn a_regression_counts_when_its_event_arrived_however_late_that_was_sent_or_processed() {
    let mut acme = Acme::open().await;
    acme.send_and_wait("Shop", "Not paid", -5 * 24 * 60).await;
    acme.press("Not paid", "Resolve now").await;
    // It happened four days ago on a device that was not connected.
    let payloads = acme.server.data_dir().join("events");
    let kept = acme.server.data_dir().join("kept");
    fs::rename(&payloads, &kept).unwrap();
    acme.server.break_disk();
    acme.send("Shop", "Not paid", -4 * 24 * 60).await;
    soon(acme.server.clock.next_deadline()).await;
    acme.server.mend_disk();
    fs::rename(&kept, &payloads).unwrap();
    acme.server.clock.advance(5 * HOUR);
    acme.until_processed().await;
    let shop = [("0", &[][..]), ("1", &["Not paid"]), ("0", &[])];
    acme.check("/", "Shop", shop).await;
    let dashboard = acme.browser.open("/").await;
    let regressions = dashboard.section("Recent Regressions").unwrap();
    assert_eq!(regressions, "Not paid Shop · 1 Jan 2030, 00:00 UTC");
    let found = format!("{}&q=lost", figure(&dashboard, "Shop", "regressed").link);
    assert!(all_titles(&mut acme.browser, &found).await.is_empty());
}

#[tokio::test]
async fn a_member_chooses_the_time_range() {
    let mut acme = Acme::open().await;
    for (title, days) in [
        ("Today", 0),
        ("This week", 6),
        ("This month", 29),
        ("Before", 31),
    ] {
        acme.send_and_wait("Shop", title, -days * 24 * 60).await;
    }
    let mut page = acme.browser.open("/").await;
    for (range, expected) in [
        ("7 days", &["This week", "Today"][..]),
        ("30 days", &["This month", "This week", "Today"]),
        ("24 hours", &["Today"]),
    ] {
        let address = page.link(range).unwrap();
        let count = expected.len().to_string();
        let expected = [(count.as_str(), expected), ("0", &[]), (&count, expected)];
        acme.check(&address, "Shop", expected).await;
        acme.check(&address, "All Projects", expected).await;
        page = acme.browser.open(&address).await;
        assert!(page.is_chosen(range), "{range}: {page}");
        let readings = page.readings();
        let (length, last) = match range {
            "7 days" => (28, "31 Dec 2029, 19:00 UTC"),
            "30 days" => (30, "31 Dec 2029, 01:00 UTC"),
            _ => (24, "1 Jan 2030, 00:00 UTC"),
        };
        assert_eq!(readings[0].len(), length);
        assert_eq!(readings[0][length - 1].0, last);
        assert_eq!(readings[0], readings[1]);
    }
    assert_eq!(acme.browser.open("/?range=1y").await.status, 404);
}

#[tokio::test]
async fn a_list_stays_what_the_figure_counted_when_time_goes_on_and_more_comes() {
    let mut acme = Acme::open().await;
    acme.send("Shop", "Not paid", -22 * 60).await;
    acme.send("Shop", "Closed", -20).await;
    acme.send_and_wait("Shop", "Old", -30 * 60).await;
    acme.press("Closed", "Resolve now").await;
    acme.send_and_wait("Shop", "Closed", -10).await;
    let dashboard = acme.browser.open("/").await;
    let figures = acme.figures(&dashboard, "Shop").map(|it| it.link);

    acme.press("Closed", "Resolve now").await;
    acme.press("Old", "Resolve now").await;
    acme.server.clock.advance(30 * HOUR);
    for title in ["Not paid", "Closed", "Old", "Later"] {
        acme.send_and_wait("Shop", title, 30 * 60).await;
    }
    let expected = [
        &["Closed", "Not paid"][..],
        &["Closed"],
        &["Closed", "Not paid"],
    ];
    for (link, expected) in figures.iter().zip(expected) {
        assert_eq!(
            all_titles(&mut acme.browser, link).await,
            expected,
            "{link}"
        );
        // The search goes another way through the index.
        let found = format!("{link}&q=closed");
        assert_eq!(
            all_titles(&mut acme.browser, &found).await,
            ["Closed"],
            "{found}"
        );
        let found = format!("{link}&q=later");
        assert!(
            all_titles(&mut acme.browser, &found).await.is_empty(),
            "{found}"
        );
    }
    let now = [
        ("1", &["Later"][..]),
        ("2", &["Closed", "Old"]),
        ("4", &["Closed", "Later", "Not paid", "Old"]),
    ];
    acme.check("/", "Shop", now).await;
}

#[tokio::test]
async fn an_event_that_comes_late_moves_when_its_issue_was_first_seen() {
    let mut acme = Acme::open().await;
    acme.send_and_wait("Shop", "Not paid", 0).await;
    let events = &["Not paid"][..];
    acme.check("/", "Shop", [("1", events), ("0", &[]), ("1", events)])
        .await;
    acme.send_and_wait("Shop", "Not paid", -5 * 60).await;
    acme.check("/", "Shop", [("1", events), ("0", &[]), ("2", events)])
        .await;
    acme.send_and_wait("Shop", "Not paid", -48 * 60).await;
    acme.check("/", "Shop", [("0", &[]), ("0", &[]), ("2", events)])
        .await;
    acme.check(
        "/?range=7d",
        "Shop",
        [("1", events), ("0", &[]), ("3", events)],
    )
    .await;
}

#[tokio::test]
async fn a_list_of_more_than_one_page_keeps_its_time_and_so_does_whatever_is_done_there() {
    let mut acme = Acme::open().await;
    acme.send("Shop", "Old", -40 * 60).await;
    for number in 10..70 {
        acme.send("Shop", &format!("New {number}"), -number).await;
    }
    acme.send_and_wait("Shop", "Old", 0).await;
    let expected: Vec<_> = (10..70).map(|number| format!("New {number}")).collect();
    let dashboard = acme.browser.open("/").await;
    let new = figure(&dashboard, "Shop", "new");
    assert_eq!(new.count, "60");
    assert_eq!(all_titles(&mut acme.browser, &new.link).await, expected);
    assert_eq!(figure(&dashboard, "Shop", "events").count, "61");

    let list = acme.browser.open(&new.link).await;
    list.shows("first seen from 31 Dec 2029, 01:00 UTC to 1 Jan 2030, 01:00 UTC");
    let preview = acme.browser.open(&list.issues()[0].link).await;
    let fields = [("name", "Later")];
    let labelled = acme.browser.submit(&preview, "Add Label", &fields).await;
    assert_eq!(
        all_titles(&mut acme.browser, &labelled.address).await,
        expected
    );
    let found = acme
        .browser
        .submit(&list, "Search", &[("label", "1")])
        .await;
    assert_eq!(
        all_titles(&mut acme.browser, &found.address).await,
        ["New 10"]
    );
    let button = "Resolve selected";
    let done = acme.browser.act_on(&list, &["New 11"], button, &[]).await;
    assert_eq!(all_titles(&mut acme.browser, &done.address).await, expected);
    let open = acme.browser.open(&list.link("Open").unwrap()).await;
    assert_eq!(all_titles(&mut acme.browser, &open.address).await.len(), 59);
    let any_time = acme
        .browser
        .open(&list.link("Show any time").unwrap())
        .await;
    assert_eq!(
        all_titles(&mut acme.browser, &any_time.address).await.len(),
        61
    );
    for wrong in ["had=lost", "had=new", "had=new&start=x&end=y"] {
        let page = acme.browser.open(&format!("/issues?{wrong}")).await;
        assert_eq!(page.status, 404, "{wrong}");
    }
}

#[tokio::test]
async fn what_needs_attention_comes_first_and_the_page_is_the_same_for_every_member() {
    let mut acme = Acme::open().await;
    acme.send("Shop", "Busy", -60).await;
    acme.send("Shop", "Busy", -30).await;
    acme.send_and_wait("Shop", "New <1>", -20).await;
    acme.send_and_wait("Till", "Back", -50 * 60).await;
    acme.press("Back", "Resolve now").await;
    acme.send_and_wait("Till", "Back", 0).await;

    let page = acme.browser.open("/").await;
    let projects = page.section("Projects").unwrap();
    let place = |name: &str| projects.find(name).unwrap();
    assert!(
        place("Till") < place("Shop") && place("Shop") < place("Quiet"),
        "{projects}"
    );
    page.shows("Waiting for the first Event");
    assert_eq!(page.link("Open the DSN").unwrap(), "/projects/3/settings");
    let newest = page.section("Newest Issues").unwrap();
    assert!(
        newest.starts_with("New <1> Shop · 31 Dec 2029, 23:40 UTC Busy Shop"),
        "{newest}"
    );
    let chart = "Events in each hour of the last 24 hours: 4 in all, at most 3 in one";
    page.shows(chart);
    let readings = page.readings();
    assert_eq!(readings.len(), 4);
    for (series, last) in readings
        .iter()
        .zip(["1 Event", "1 Event", "0 Events", "0 Events"])
    {
        assert_eq!(series.len(), 24);
        assert_eq!(series[0].0, "31 Dec 2029, 01:00 UTC");
        assert!(series[..22].iter().all(|(_, value)| value == "0 Events"));
        assert_eq!(series[23].0, "1 Jan 2030, 00:00 UTC");
        assert_eq!(series[23].1, last);
    }
    assert_eq!(readings[0][22].1, "3 Events");
    assert_eq!(readings[2][22].1, "3 Events");

    // The middle of the page, without what the frame says about who it is.
    let middle = |page: &Page| page.middle().html;
    let vera = ("Vera", "vera@example.com");
    let mut viewer = join(&acme.server, &mut acme.browser, vera, "viewer").await;
    let seen = viewer.open("/").await;
    seen.shows_role("Viewer");
    assert_eq!(middle(&seen), middle(&page));
}
