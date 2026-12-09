//! Channels that fail: each waits alone, and the others send on time.

use std::time::Duration;

use jiff::Timestamp;

use crate::{
    alerting::{MINUTE, PAGE, Team, issues},
    support::{
        mail::MailServer,
        people::accept,
        sdk::{Sdk, create_project, event_id, open_until_it_shows},
        soon,
    },
};

const UNAVAILABLE: &str = "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n";
const TAKEN: &str = "HTTP/1.1 204 No Content\r\n\r\n";

/// A failure after which the receiver asks for 10 minutes.
const LATER: &str =
    "HTTP/1.1 503 Service Unavailable\r\nretry-after: 600\r\ncontent-length: 0\r\n\r\n";

impl Team {
    /// Waits until the only time that the server sleeps until is between `shortest` and `longest` from now, and returns
    /// it.
    pub async fn until_sleeps_for(&self, shortest: f64, longest: f64) -> Timestamp {
        let clock = &self.server.clock;
        let is_due = async {
            loop {
                let now = clock.now();
                if let [at] = clock.deadlines()[..] {
                    let left = at.duration_since(now).as_secs_f64();
                    if (shortest..=longest).contains(&left) {
                        return at;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(is_due).await
    }

    /// Moves the clock to `at`.
    pub fn advance_to(&self, at: Timestamp) {
        let clock = &self.server.clock;
        let by = at.duration_since(clock.now());
        clock.advance(Duration::try_from(by).unwrap());
    }
}

/// A row on the page of Channels.
fn row(page: &str, name: &str) -> String {
    let rows = page.split("<li>").skip(1);
    let mut rows = rows.filter(|row| row.contains(&format!("<b>{name}</b>")));
    rows.next()
        .unwrap()
        .split("</li>")
        .next()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_channel_that_fails_pauses_alone_and_what_waited_goes_out_together() {
    let mut team = Team::start().await;
    let mut witness = team
        .add_channel("Witness", "witness.example.com", "93.184.215.15")
        .await;
    team.add_rule("Everything", &[("channel-1", "on"), ("channel-2", "on")])
        .await;
    team.receiver.reply(UNAVAILABLE);
    team.send("First").await;
    team.until_listed("First").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    let first = team.receiver.next().await;
    witness.next().await;

    // Each pause is about twice as long as the one before, and the same Notification tests the Channel.
    let at = team.until_sleeps_for(2.0, 2.5).await;
    let page = team.browser.open(PAGE).await.html;
    let paused = row(&page, "On call");
    assert!(paused.contains(">Paused</span>"), "{paused}");
    assert!(paused.contains("<b>Paused until 1 Jan 2030, 00:01 UTC, after a failure.</b> The receiver refused it with the status 503."), "{paused}");
    assert!(row(&page, "Witness").contains(">On</span>"));
    team.advance_to(at);
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    assert_eq!(again.body, first.body);
    let at = team.until_sleeps_for(4.0, 5.0).await;
    // Never for less than the receiver asks.
    team.receiver.reply(LATER);
    team.advance_to(at);
    team.receiver.next().await;
    let resumes_at = team.until_sleeps_for(600.0, 600.0).await;

    // What happens meanwhile reaches the others on time, and waits for this one.
    for titles in [&["Second"][..], &["Third", "Hushed"]] {
        for title in titles {
            team.send(title).await;
            team.until_listed(title).await;
        }
        team.server.clock.advance(MINUTE);
        let notified = witness.next().await.json();
        assert_eq!(issues(&notified).len(), titles.len());
    }
    team.press(4, "Mute forever", &[]).await;
    assert!(team.receiver.is_empty());

    team.receiver.reply(TAKEN);
    team.advance_to(resumes_at);
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    assert_eq!(again.body, first.body);
    // Without what was muted since.
    let digest = team.receiver.next().await.json();
    assert_eq!(digest["kind"], "digest");
    let new = |title: &str| (title.to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&digest), [new("Second"), new("Third")]);
    team.until_idle().await;
    assert!(team.receiver.is_empty() && witness.is_empty());
    let page = team.browser.open(PAGE).await.html;
    assert!(row(&page, "On call").contains(">On</span>"));
}

/// Lets `email` join with `role`, through an Invitation that `mail` gets.
async fn join_by_email(team: &mut Team, mail: &mut MailServer, email: &str, role: &str) {
    let members = team.browser.open("/members").await;
    let fields = [("email", email), ("role", role)];
    let sent = team
        .browser
        .submit(&members, "Send Invitation", &fields)
        .await;
    sent.shows("Invitation emailed to");
    let link = mail.next().await.link();
    let link = link.strip_prefix(team.server.origin()).unwrap();
    let (_, page) = accept(&team.server, link, role).await;
    page.shows("<h1>Dashboard</h1>");
}

#[tokio::test]
async fn a_permanent_error_stops_a_channel_at_once_and_owners_and_admins_are_told() {
    let mut mail = MailServer::start();
    let mut team = Team::start_with(Some(&mail)).await;
    join_by_email(&mut team, &mut mail, "hana@example.com", "admin").await;
    join_by_email(&mut team, &mut mail, "omar@example.com", "contributor").await;
    team.add_rule("Everything", &[]).await;
    team.receiver
        .reply("HTTP/1.1 410 Gone\r\ncontent-length: 0\r\n\r\n");
    team.send("Gone").await;
    team.until_listed("Gone").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    let tried = team.receiver.next().await;

    let mut told = Vec::new();
    for _ in 0..2 {
        let email = mail.next().await;
        assert_eq!(email.subject, "The Channel On call of Shop was stopped");
        let origin = team.server.origin();
        for line in [
            "Warder stopped sending Notifications to the Channel On call of Shop.",
            "The receiver refused it with the status 410.",
            &format!("{origin}/projects/1/notifications"),
        ] {
            assert!(email.text.contains(line), "{}", email.text);
        }
        told.push(email.recipient);
    }
    told.sort();
    assert_eq!(told, ["amira@example.com", "hana@example.com"]);
    let page = team.browser.open(PAGE).await;
    let stopped = row(&page.html, "On call");
    assert!(stopped.contains(">Stopped</span>"), "{stopped}");
    assert!(stopped.contains("<b>Stopped 1 Jan 2030, 00:01 UTC.</b> The receiver refused it with the status 410. Nothing is sent to it until it is resumed."), "{stopped}");

    // Nothing more is sent, and no timer waits but the one to drop what waits.
    team.send("Meanwhile").await;
    team.until_waiting("2 Notifications with 2 Issues wait.")
        .await;
    team.server.clock.advance(MINUTE);
    let at = team.until_sleeps_for(86_340.0, 86_400.0).await;
    assert_eq!(at, "2030-01-02T00:01:00Z".parse().unwrap());
    assert!(team.receiver.is_empty() && mail.is_empty());

    // What waited goes out together once it is resumed.
    team.receiver.reply(TAKEN);
    let resumed = team.browser.submit(&page, "Resume On call", &[]).await;
    resumed.shows(">On</span>");
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), tried.header("webhook-id"));
    let notified = team.receiver.next().await.json();
    let new = |title: &str| (title.to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&notified), [new("Meanwhile")]);
    team.until_idle().await;
    assert!(team.receiver.is_empty() && mail.is_empty());
}

#[tokio::test]
async fn a_day_without_a_success_stops_a_channel_and_what_waited_a_day_is_dropped() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    // Every 6 hours, as the receiver asks.
    team.receiver.reply(
        "HTTP/1.1 503 Service Unavailable\r\nretry-after: 21600\r\ncontent-length: 0\r\n\r\n",
    );
    team.send("First").await;
    team.until_listed("First").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    let first = team.receiver.next().await;
    team.send("Second").await;
    team.until_listed("Second").await;
    for _ in 0..3 {
        let at = team.until_sleeps_for(21_600.0, 21_600.0).await;
        team.advance_to(at);
        let again = team.receiver.next().await;
        assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    }
    // The first is dropped as it waited a day, and the next fails a day after the first failure.
    let at = team.until_sleeps_for(21_600.0, 21_600.0).await;
    team.advance_to(at);
    let second = team.receiver.next().await.json();
    assert_eq!(issues(&second)[0].0, "Second");
    let said = "<b>Stopped 2 Jan 2030, 00:01 UTC.</b>";
    let page = open_until_it_shows(&mut team.browser, PAGE, said).await;
    let stopped = row(&page.html, "On call");
    assert!(stopped.contains("<b>Stopped 2 Jan 2030, 00:01 UTC.</b> Nothing reached the receiver for 24 hours. The last time: The receiver refused it with the status 503."), "{stopped}");
    assert!(
        stopped.contains("1 Notification waited a day and was dropped."),
        "{stopped}"
    );

    // What still waits is dropped once it waited a day, and then nothing is left to wake for.
    let at = team.until_sleeps_for(0.0, 60.0).await;
    team.advance_to(at);
    let dropped = "2 Notifications waited a day and were dropped.";
    let page = open_until_it_shows(&mut team.browser, PAGE, dropped).await;
    let stopped = row(&page.html, "On call");
    team.until_idle().await;
    assert!(!stopped.contains(" Issue"), "{stopped}");
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn a_pause_survives_a_restart_and_a_test_goes_ahead_of_it() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.receiver.reply(LATER);
    team.send("First").await;
    team.until_listed("First").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);
    let first = team.receiver.next().await;
    let resumes_at = team.until_sleeps_for(600.0, 600.0).await;
    team.send("Second").await;
    team.until_listed("Second").await;
    team.server.clock.advance(MINUTE);

    let Team {
        server,
        browser,
        receiver,
        secret,
        internet,
        sent,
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
        sent,
        internet,
    };
    assert_eq!(team.until_sleeps_for(0.0, 600.0).await, resumes_at);
    let page = team.browser.open(PAGE).await;
    let paused = row(&page.html, "On call");
    assert!(
        paused.contains("<b>Paused until 1 Jan 2030, 00:11 UTC"),
        "{paused}"
    );

    // A test waits for what the receiver asked for.
    team.receiver.reply(TAKEN);
    let (action, fields) = page.form("Send test");
    let mut browser = team.browser.clone();
    let pressed = tokio::spawn(async move { browser.post(&action, &fields).await });
    let waits = async {
        while !team.server.clock.deadlines().contains(&resumes_at)
            || team.server.clock.deadlines().len() < 2
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(waits).await;
    // The page waits to see what came of it, and the test may not have started yet.
    open_until_it_shows(&mut team.browser, PAGE, "The test is being sent.").await;
    team.server.clock.advance(Duration::from_secs(3));
    soon(pressed)
        .await
        .unwrap()
        .shows("The test is being sent.");
    assert!(team.receiver.is_empty());
    team.advance_to(resumes_at);
    let test = team.receiver.next().await.json();
    assert_eq!(test["kind"], "test");
    // Its success ends the pause, so what waited goes out at once.
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    let notified = team.receiver.next().await.json();
    assert_eq!(issues(&notified)[0].0, "Second");
    team.until_idle().await;

    // Without anything the receiver asked for, a test does not wait for the pause.
    team.receiver.reply(UNAVAILABLE);
    team.send("Third").await;
    team.until_listed("Third").await;
    team.until_due("00:12:00").await;
    team.server.clock.advance(MINUTE);
    let third = team.receiver.next().await;
    team.until_sleeps_for(2.0, 2.5).await;
    team.receiver.reply(TAKEN);
    let page = team.browser.open(PAGE).await;
    let tested = team.browser.submit(&page, "Send test", &[]).await;
    tested.shows("The test was delivered");
    assert_eq!(team.receiver.next().await.json()["kind"], "test");
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), third.header("webhook-id"));
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn a_channel_sends_five_quickly_and_then_one_every_ten_seconds() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.send("Spaced").await;
    team.until_listed("Spaced").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(Duration::from_secs(55));
    // Tests do not wait, but they count.
    let mut page = team.browser.open(PAGE).await;
    for _ in 0..5 {
        page = team.browser.submit(&page, "Send test", &[]).await;
        page.shows("The test was delivered");
        team.receiver.next().await;
    }
    team.server.clock.advance(Duration::from_secs(5));
    let at = team.until_sleeps_for(5.0, 5.0).await;
    let page = team.browser.open(PAGE).await;
    page.shows(
        "It sent 5 Notifications in a short time, so the next waits until 1 Jan 2030, 00:01 UTC.",
    );
    assert!(team.receiver.is_empty());
    team.advance_to(at);
    assert_eq!(team.notified().await["kind"], "issues");
    let sent = async {
        while team.browser.open(PAGE).await.html.contains("It sent 5") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(sent).await;
    team.until_idle().await;
}

/// How many Channels of one Project hang, more than can be sent to at once.
const HANGING: usize = 10;

#[tokio::test]
async fn while_one_projects_receivers_hang_the_others_get_their_notifications_on_time() {
    let mut team = Team::start().await;
    team.receiver.reply("");
    let mut hanging = Vec::new();
    for number in 2..=HANGING {
        let host = format!("hook-{number}.example.com");
        let receiver = team
            .add_channel(
                &format!("Hook {number}"),
                &host,
                &format!("93.184.215.{number}"),
            )
            .await;
        receiver.reply("");
        hanging.push(receiver);
    }
    let channels: Vec<_> = (1..=HANGING)
        .map(|it| (format!("channel-{it}"), "on"))
        .collect();
    let fields: Vec<_> = channels
        .iter()
        .map(|(name, on)| (name.as_str(), *on))
        .collect();
    team.add_rule("Everything", &fields).await;

    // Another Project, with a receiver that answers.
    let healthy = team
        .internet
        .receiver("healthy.example.com", "93.184.216.1")
        .await;
    let other = create_project(&mut team.browser, "Billing").await;
    let other_sdk = Sdk::new(&other);
    let page = team.browser.open("/projects/2/notifications").await;
    let fields = [
        ("name", "Billing"),
        ("address", "https://healthy.example.com/in"),
    ];
    let added = team
        .browser
        .submit(&page, "Add webhook Channel", &fields)
        .await;
    let fields = [("name", "Everything")];
    team.browser
        .submit(&added, "Save new Alert rule", &fields)
        .await
        .shows("The Alert rule was saved.");
    let mut healthy = healthy;

    team.send("Shop is down").await;
    team.until_listed("Shop is down").await;
    let event = serde_json::json!({ "message": "Billing is down" });
    other_sdk.capture(&event_id(100), &event).await;
    let mut browser = team.browser.clone();
    open_until_it_shows(&mut browser, "/projects/2/issues", "Billing is down").await;
    team.until_due("00:01:00").await;
    team.server.clock.advance(MINUTE);

    // The other Project's comes at once, while 8 of these hang.
    let notified = healthy.next().await.json();
    assert_eq!(issues(&notified)[0].0, "Billing is down");
    let mut all = vec![team.receiver];
    all.extend(hanging);
    let reached = async {
        loop {
            let reached = all.iter().filter(|it| !it.is_empty()).count();
            if reached >= 8 {
                return reached;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    assert_eq!(soon(reached).await, 8);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(all.iter().filter(|it| !it.is_empty()).count(), 8);
    // Once their time is up, the rest get theirs.
    team.server.clock.advance(Duration::from_secs(10));
    for receiver in &mut all {
        receiver.next().await;
    }
}
