//! Alert rules, and the Notifications that they send.

use std::time::Duration;

use serde_json::{Value, json};
use standardwebhooks::Webhook;

use crate::support::{
    browser::{Browser, Page},
    internet::{Internet, Receiver},
    people::set_up,
    sdk::{Sdk, create_project, event_id, open_until_it_shows},
    server::TestServer,
    shop::history,
    soon,
};

const PAGE: &str = "/projects/1/notifications";
const MINUTE: Duration = Duration::from_secs(60);

/// A Project with a webhook Channel, whose receiver the test reads.
struct Team {
    server: TestServer,
    browser: Browser,
    sdk: Sdk,
    receiver: Receiver,
    secret: String,
    sent: usize,
    internet: Internet,
}

impl Team {
    async fn start() -> Self {
        let internet = Internet::new();
        let receiver = internet
            .receiver("hooks.example.com", "93.184.215.14")
            .await;
        let server = TestServer::start_with_outbound(internet.outbound("", false)).await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        let page = browser.open(PAGE).await;
        let fields = [
            ("name", "On call"),
            ("address", "https://hooks.example.com/in"),
        ];
        let added = browser.submit(&page, "Add Channel", &fields).await;
        let secret = added.code().into_iter().find(|it| it.starts_with("whsec_"));
        Self {
            server,
            browser,
            sdk,
            receiver,
            secret: secret.unwrap(),
            sent: 0,
            internet,
        }
    }

    /// Adds another Channel, called `name`, to a receiver of its own at `host`, which is at `address`.
    async fn add_channel(&mut self, name: &str, host: &str, address: &str) -> Receiver {
        let receiver = self.internet.receiver(host, address).await;
        let page = self.browser.open(PAGE).await;
        let address = format!("https://{host}/in");
        let fields = [("name", name), ("address", &address)];
        let added = self.browser.submit(&page, "Add Channel", &fields).await;
        added.shows("The Channel was added.");
        receiver
    }

    /// Adds a rule with what a new one starts with, and `fields`.
    async fn add_rule(&mut self, name: &str, fields: &[(&str, &str)]) -> Page {
        let page = self.browser.open(PAGE).await;
        let fields = [&[("name", name)], fields].concat();
        let added = self
            .browser
            .submit(&page, "Save new Alert rule", &fields)
            .await;
        added.shows("The Alert rule was saved.");
        added
    }

    /// Sends an Event of the Issue called `title`.
    async fn send(&mut self, title: &str) {
        self.sent += 1;
        let event = json!({ "message": title, "fingerprint": [title] });
        self.sdk.capture(&event_id(self.sent), &event).await;
    }

    /// Waits until the list of all Issues shows `title`.
    async fn until_listed(&mut self, title: &str) -> Page {
        let list = "/projects/1/issues?state=all";
        open_until_it_shows(&mut self.browser, list, &format!(">{title}<")).await
    }

    /// Waits until the server sleeps until that time of 1 January 2030, in UTC.
    async fn until_due(&self, time: &str) {
        let due: jiff::Timestamp = format!("2030-01-01T{time}Z").parse().unwrap();
        let is_due = async {
            while !self.server.clock.deadlines().contains(&due) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(is_due).await;
    }

    /// Presses `button` on the page of the Issue with the id `issue`, with `fields`.
    async fn press(&mut self, issue: i64, button: &str, fields: &[(&str, &str)]) -> Page {
        let page = self
            .browser
            .open(&format!("/projects/1/issues/{issue}"))
            .await;
        let pressed = self.browser.submit(&page, button, fields).await;
        assert_eq!(pressed.status, 200, "{button}");
        pressed
    }

    /// Waits until the history of the Issue with the id `issue` starts with `entry`.
    async fn until_history(&mut self, issue: i64, entry: &str) {
        let page = format!("/projects/1/issues/{issue}");
        let is_there = async {
            while !history(&self.browser.open(&page).await)[0].starts_with(entry) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        soon(is_there).await;
    }

    /// Waits until the Channels say `waiting` about what waits for them, which shows what was gathered.
    async fn until_waiting(&mut self, waiting: &str) {
        open_until_it_shows(&mut self.browser, PAGE, waiting).await;
    }

    /// Lets time pass until nothing waits any more.
    async fn until_idle(&self) {
        let idle = async {
            while !self.server.clock.deadlines().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(idle).await;
    }

    /// The next Notification that arrives, which has to be signed.
    async fn notified(&mut self) -> Value {
        let received = self.receiver.next().await;
        let now = self.server.clock.now().as_second();
        let webhook = Webhook::new(&self.secret).unwrap();
        let verified = webhook.verify_with_timestamp(&received.body, &received.headers, now);
        assert!(verified.is_ok(), "{received:?}");
        received.json()
    }
}

/// The titles of the Issues in a Notification, each with what happened.
fn issues(notified: &Value) -> Vec<(String, String)> {
    let issues = notified["issues"].as_array().unwrap();
    let issues = issues.iter().map(|issue| {
        let title = issue["title"].as_str().unwrap().to_owned();
        (title, issue["happening"].as_str().unwrap().to_owned())
    });
    issues.collect()
}

#[tokio::test]
async fn new_issues_within_a_minute_go_out_together_and_nothing_from_before_the_rule() {
    let mut team = Team::start().await;
    team.send("From before").await;
    team.until_listed("From before").await;
    let added = team.add_rule("Everything", &[]).await;
    added.shows("<b>Everything</b>");
    added.shows("New Issues, Regressions and ended Mutes to On call");

    team.send("Card declined").await;
    team.send("From before").await;
    team.until_listed("Card declined").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE / 2);
    team.send("Out of stock").await;
    team.until_waiting(
        "1 Notification with 2 Issues waits. The next is due 1 Jan 2030, 00:01 UTC.",
    )
    .await;
    assert!(team.receiver.is_empty());

    team.server.clock.advance(MINUTE / 2);
    let notified = team.notified().await;
    let origin = team.server.origin().to_owned();
    assert_eq!(
        notified,
        json!({
            "version": 1,
            "kind": "issues",
            "project": { "id": 1, "name": "Shop", "url": format!("{origin}/projects/1/issues") },
            "count": 2,
            "issues": [
                {
                    "id": 2,
                    "title": "Card declined",
                    "happening": "new_issue",
                    "url": format!("{origin}/projects/1/issues/2"),
                },
                {
                    "id": 3,
                    "title": "Out of stock",
                    "happening": "new_issue",
                    "url": format!("{origin}/projects/1/issues/3"),
                },
            ],
        })
    );
    // Nothing waits any more.
    let idle = async {
        while !team.server.clock.deadlines().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(idle).await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn a_rule_names_an_issue_at_most_once_in_five_minutes() {
    let mut team = Team::start().await;
    let fields = [("new_issues", ""), ("ended_mutes", "")];
    let added = team.add_rule("Comebacks", &fields).await;
    added.shows("Regressions to On call");
    team.send("Card declined").await;
    team.until_listed("Card declined").await;
    team.press(1, "Resolve now", &[]).await;
    team.send("Card declined").await;
    team.until_history(1, "Regression").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    let notified = team.notified().await;
    let regressed = ("Card declined".to_owned(), "regression".to_owned());
    assert_eq!(issues(&notified), std::slice::from_ref(&regressed));

    // Again within five minutes of the first.
    team.press(1, "Resolve now", &[]).await;
    team.send("Card declined").await;
    team.until_history(1, "Regression").await;
    team.server.clock.advance(4 * MINUTE);
    team.press(1, "Resolve now", &[]).await;
    team.send("Card declined").await;
    team.send("Out of stock").await;
    team.until_history(1, "Regression").await;
    team.until_listed("Out of stock").await;
    team.until_due("00:06:00").await;
    team.server.clock.advance(MINUTE);
    assert_eq!(issues(&team.notified().await), [regressed]);
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn muted_issues_send_nothing_until_their_mute_ends_by_itself() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.send("Noise").await;
    team.until_listed("Noise").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    team.notified().await;

    // Muted before its Notification is due, it is left out of it, and one with nothing else is not sent at all.
    team.send("Flaky").await;
    team.send("Real").await;
    team.until_waiting("with 2 Issues").await;
    team.press(2, "Mute forever", &[]).await;
    team.until_due("00:02:00").await;
    team.server.clock.advance(MINUTE);
    let new = |title: &str| (title.to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&team.notified().await), [new("Real")]);

    // A Mute that a person ends is no news to them.
    team.press(1, "Mute forever", &[]).await;
    team.send("Noise").await;
    team.press(1, "End Mute", &[]).await;
    team.until_history(1, "Mute ended by Amira Khan").await;
    team.server.clock.advance(5 * MINUTE);
    team.press(1, "Mute until then", &[("until", "2030-01-01T00:10")])
        .await;
    team.send("Noise").await;
    team.until_due("00:10:00").await;
    team.server.clock.advance(3 * MINUTE);
    team.until_history(1, "Mute ended").await;
    team.until_due("00:11:00").await;
    team.server.clock.advance(MINUTE);
    let ended = ("Noise".to_owned(), "ended_mute".to_owned());
    assert_eq!(issues(&team.notified().await), [ended]);

    // The fourth in the hour waits for its end, and all of it is muted by then.
    team.send("Lonely").await;
    team.until_listed("Lonely").await;
    team.press(4, "Mute forever", &[]).await;
    team.until_due("01:00:00").await;
    team.server.clock.advance(60 * MINUTE);
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn after_three_notifications_in_an_hour_the_rest_go_out_together_at_its_end() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    let new = |title: String| (title, "new_issue".to_owned());
    for (minute, title) in ["A", "B", "C"].into_iter().enumerate() {
        team.send(title).await;
        team.until_listed(title).await;
        team.until_due(&format!("00:0{}:00", minute + 1)).await;
        team.server.clock.advance(MINUTE);
        let notified = team.notified().await;
        assert_eq!(notified["kind"], "issues");
        assert_eq!(issues(&notified), [new(title.to_owned())]);
    }
    let late: Vec<String> = (1..=22).map(|number| format!("Late {number}")).collect();
    for title in &late[..21] {
        team.send(title).await;
    }
    team.until_waiting(
        "1 Notification with 21 Issues waits. The next is due 1 Jan 2030, 01:00 UTC.",
    )
    .await;
    team.until_due("01:00:00").await;
    team.server.clock.advance(26 * MINUTE);
    team.send("Late 22").await;
    team.until_waiting("with 22 Issues").await;
    team.server.clock.advance(31 * MINUTE);
    let notified = team.notified().await;
    assert_eq!(notified["kind"], "digest");
    assert_eq!(notified["count"], 22);
    let named: Vec<_> = late[..20].iter().cloned().map(new).collect();
    assert_eq!(issues(&notified), named);

    // Another hour starts afresh.
    team.send("D").await;
    team.until_listed("D").await;
    team.until_due("01:01:00").await;
    team.server.clock.advance(MINUTE);
    let notified = team.notified().await;
    assert_eq!(notified["kind"], "issues");
    assert_eq!(issues(&notified), [new("D".to_owned())]);
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn a_rule_is_changed_turned_off_and_deleted() {
    let mut team = Team::start().await;
    let mut witness = team
        .add_channel("Witness", "witness.example.com", "93.184.215.15")
        .await;
    // What reaches it was gathered for the other rules too, as all rules are asked at once.
    let page = team.browser.open(PAGE).await;
    let fields = [("name", "All to witness"), ("channel-2", "on")];
    team.browser
        .submit(&page, "Save new Alert rule", &fields)
        .await;
    let mut step = async |team: &mut Team, title: &str| {
        team.send(title).await;
        team.until_listed(title).await;
        team.server.clock.advance(MINUTE);
        let notified = witness.next().await.json();
        assert_eq!(issues(&notified)[0].0, title);
    };

    // What is chosen is refused if it says nothing.
    let page = team.browser.open(PAGE).await;
    let fields = [
        ("name", ""),
        ("new_issues", ""),
        ("regressions", ""),
        ("ended_mutes", ""),
    ];
    let refused = team
        .browser
        .submit(&page, "Save new Alert rule", &fields)
        .await;
    assert_eq!(refused.status, 422);
    for problem in [
        "Enter a name.",
        "Choose at least one happening.",
        "Choose at least one Channel.",
    ] {
        assert!(refused.html.contains(problem), "{problem}");
    }
    let added = team.add_rule("Paging", &[("channel-1", "on")]).await;
    added.shows("New Issues, Regressions and ended Mutes to On call");
    step(&mut team, "Both").await;
    let notified = team.notified().await;
    assert_eq!(issues(&notified)[0].0, "Both");

    let page = team.browser.open(PAGE).await;
    let fields = [
        ("name", "Comebacks"),
        ("new_issues", ""),
        ("ended_mutes", ""),
    ];
    let changed = team
        .browser
        .submit(&page, "Save Alert rule Paging", &fields)
        .await;
    changed.shows("The Alert rule was saved.");
    changed.shows("<b>Comebacks</b>");
    changed.shows("Regressions to On call<");
    step(&mut team, "Only new").await;

    let page = team.browser.open(PAGE).await;
    let off = team
        .browser
        .submit(&page, "Turn off the Alert rule Comebacks", &[])
        .await;
    off.shows(">Off</span>");
    step(&mut team, "While off").await;
    let on = team
        .browser
        .submit(&off, "Turn on the Alert rule Comebacks", &[])
        .await;
    on.shows(">On</span>");
    let deleted = team
        .browser
        .submit(&on, "Delete Alert rule Comebacks", &[])
        .await;
    deleted.shows("The Alert rule was deleted.");
    deleted.shows("All to witness");
    // The witness has had three Notifications in this hour.
    team.server.clock.advance(60 * MINUTE);
    step(&mut team, "Once deleted").await;
    assert!(team.receiver.is_empty());

    // A rule whose Channels are all deleted sends nothing, and says so.
    let fields = [("channel-1", "on"), ("channel-2", "")];
    team.add_rule("Paging", &fields).await;
    team.send("Waits").await;
    team.until_listed("Waits").await;
    team.until_due("01:05:00").await;
    let page = team.browser.open(PAGE).await;
    let deleted = team.browser.submit(&page, "Delete Channel", &[]).await;
    deleted.shows("to no Channel: its Channels were deleted.");
    team.server.clock.advance(MINUTE);
    let notified = witness.next().await.json();
    assert_eq!(issues(&notified)[0].0, "Waits");
    team.until_idle().await;
    assert!(team.receiver.is_empty() && witness.is_empty());
    for button in [
        "Save Alert rule Paging",
        "Turn off the Alert rule Paging",
        "Delete Alert rule Paging",
    ] {
        let (action, fields) = deleted.form(button);
        let action = action.replace("/projects/1/", "/projects/2/");
        assert_eq!(
            team.browser.post(&action, &fields).await.status,
            404,
            "{button}"
        );
    }
}

#[tokio::test]
async fn while_the_operator_mutes_notifications_nothing_leaves_also_after_a_restart() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.send("Waited").await;
    team.until_listed("Waited").await;
    team.until_due("00:01:00").await;
    let before = team.browser.open(PAGE).await;
    let settings = team.browser.open("/organisation/settings").await;
    settings.shows("Alert rules send what they are set to.");
    let muted = team
        .browser
        .submit(&settings, "Mute all Notifications", &[])
        .await;
    muted.shows(
        "<span class=\"badge\" data-variant=\"warning\">Muted</span> since 1 Jan 2030, 00:00 UTC.",
    );
    team.server.clock.advance(MINUTE);
    team.send("Meanwhile").await;
    team.until_listed("Meanwhile").await;
    team.until_idle().await;
    let page = team.browser.open(PAGE).await;
    page.shows("All Notifications are muted on this server since 1 Jan 2030, 00:00 UTC.");
    assert!(!page.offers("Send test"));
    // A form that was open sends nothing either.
    let tested = team.browser.submit(&before, "Send test", &[]).await;
    tested.shows("Not tested yet.");

    let Team {
        server,
        browser,
        receiver,
        secret,
        internet,
        ..
    } = team;
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    let mut team = Team {
        server,
        browser,
        sdk,
        receiver,
        secret,
        sent: 2,
        internet,
    };
    team.server.clock.advance(MINUTE);
    team.until_idle().await;
    assert!(team.receiver.is_empty());
    let settings = team.browser.open("/organisation/settings").await;
    let resumed = team
        .browser
        .submit(&settings, "Resume Notifications", &[])
        .await;
    resumed.shows("Alert rules send what they are set to.");
    let new = |title: &str| (title.to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&team.notified().await), [new("Waited")]);
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn a_notification_that_fails_is_sent_again_unchanged() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.receiver
        .reply("HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n");
    team.send("Card declined").await;
    team.until_listed("Card declined").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    let first = team.receiver.next().await;
    team.until_due("00:01:02").await;
    team.server.clock.advance(Duration::from_secs(2));
    team.receiver.next().await;
    // Each pause is twice as long as the one before.
    team.until_due("00:01:06").await;
    team.receiver.reply("HTTP/1.1 204 No Content\r\n\r\n");
    team.server.clock.advance(Duration::from_secs(4));
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    assert_eq!(again.body, first.body);
    assert_ne!(
        again.header("webhook-timestamp"),
        first.header("webhook-timestamp")
    );
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn a_channel_that_is_turned_off_gets_nothing_and_what_waited_for_it_is_dropped() {
    let mut team = Team::start().await;
    let mut witness = team
        .add_channel("Witness", "witness.example.com", "93.184.215.15")
        .await;
    let fields = [("channel-1", "on"), ("channel-2", "on")];
    team.add_rule("Everything", &fields).await;
    team.send("Dropped").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;
    let page = team.browser.open(PAGE).await;
    let off = team.browser.submit(&page, "Turn off On call", &[]).await;
    team.server.clock.advance(MINUTE);
    witness.next().await;
    // Once the witness has it, it was gathered for both.
    team.send("While off").await;
    team.until_listed("While off").await;
    team.until_due("00:02:00").await;
    team.server.clock.advance(MINUTE);
    witness.next().await;
    team.browser.submit(&off, "Turn on On call", &[]).await;
    team.send("Once on").await;
    team.until_listed("Once on").await;
    team.until_due("00:03:00").await;
    team.server.clock.advance(MINUTE);
    let new = |title: &str| (title.to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&team.notified().await), [new("Once on")]);
    witness.next().await;
}
