//! What an Extension says of each Organisation (ADRs 0017 and 0018): who is an Operator, and its limits, which expiry and
//! Invitations follow.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use warder::extension::{LIMITS_WAIT, Limits};

use crate::{
    expiring::{log_files, until_status},
    self_health::open_self_health,
    support::{
        browser::{Browser, Page},
        extension::{LimitsRule, TestExtension},
        people::{invite, join, set_up, sign_in},
        sdk::{Sdk, create_project, event_id, log, until_processed},
        server::TestServer,
        soon,
    },
};

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

const SETTINGS: &str = "/organisation/settings";

/// What only an Operator is offered on the Settings.
const OPERATORS_BUTTONS: [&str; 3] = [
    "Mute all Notifications",
    "Save Retention periods",
    "Save disk limits",
];

/// Sends the form of `button` on `page` from `browser`, with its own form token.
async fn send_as(browser: &mut Browser, page: &Page, button: &str) -> Page {
    let (action, mut form) = page.form(button);
    let own = browser.open("/account").await;
    let token = own.field("form_token").attributes["value"].clone();
    form.insert("form_token".to_owned(), token);
    browser.post(&action, &form).await
}

#[tokio::test]
async fn an_extension_says_who_is_an_operator_and_every_page_of_the_operator_follows_it() {
    let extension = TestExtension::new();
    // Hana, the second User, runs the installation. Amira, the Owner, does not.
    extension.name_operators(|member| member.user_id == 2);
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let hana = ("Hana Sato", "hana@example.com");
    let mut hana = join(&server, &mut amira, hana, "admin").await;

    open_self_health(&mut hana).await;
    let members = hana.open("/members").await;
    let settings = members.link("Settings").expect("a tab for the Settings");
    let settings = hana.open(&settings).await;
    assert_eq!(settings.status, 200);
    for button in OPERATORS_BUTTONS {
        assert!(settings.offers(button), "{button}");
    }
    // What is the Organisation's stays its Owners'.
    assert!(!settings.offers("Require 2FA"));
    assert_eq!(
        send_as(&mut hana, &settings, "Mute all Notifications")
            .await
            .status,
        200
    );
    let refused = amira.open(SETTINGS).await;
    let refused = send_as(&mut hana, &refused, "Require 2FA").await;
    assert_eq!(refused.status, 403);
    let dashboard = hana.open("/").await;
    dashboard.shows("Self-health needs attention.</b> All Notifications are muted.");

    let members = amira.open("/members").await;
    assert_eq!(members.link("Self-health"), None);
    assert_eq!(amira.open("/organisation/self-health").await.status, 403);
    let dashboard = amira.open("/").await;
    assert!(!dashboard.html.contains("Self-health needs attention"));
    let own = amira.open(SETTINGS).await;
    assert!(own.offers("Require 2FA"));
    let operators = hana.open(SETTINGS).await;
    for button in OPERATORS_BUTTONS {
        assert!(!own.offers(button), "{button}");
        let button = if button.starts_with("Mute") {
            "Resume Notifications"
        } else {
            button
        };
        let sent = send_as(&mut amira, &operators, button).await;
        assert_eq!(sent.status, 403, "{button}");
    }
}

/// What the field for the address says is wrong, if anything.
fn problem(page: &Page) -> Option<String> {
    let (_, after) = page
        .html
        .split_once("class=\"field-error\" id=\"email-note\">")?;
    Some(Page::text_of(after.split("</p>").next().unwrap()))
}

#[tokio::test]
async fn an_extension_limits_the_invitations_of_a_day_and_an_inviter_over_it_is_told_so() {
    let extension = TestExtension::new();
    let limits = Limits {
        invitations_a_day: Some(2),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(limits));
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let first = invite(&mut amira, "vera@example.com", "viewer").await;
    first.shows("Invitation created for vera@example.com.");
    // A new link counts as another.
    let page = amira.open("/members").await;
    let again = amira
        .submit(&page, "New link for vera@example.com", &[])
        .await;
    again.shows("Invitation created for vera@example.com.");

    server.clock.advance(HOUR);
    let over =
        "This Organisation may make 2 Invitations in 24 hours, and has made them. Try again later.";
    let refused = invite(&mut amira, "colin@example.com", "viewer").await;
    assert_eq!(refused.status, 422);
    assert_eq!(problem(&refused).as_deref(), Some(over));
    let page = amira.open("/members").await;
    let refused = amira
        .submit(&page, "New link for vera@example.com", &[])
        .await;
    assert_eq!(refused.status, 422);
    let banner = format!("<b>No new link was made.</b> {over}");
    assert!(refused.html.contains(&banner), "{}", refused.html);

    // A day after the first two.
    server.clock.advance(Duration::from_secs(23 * 60 * 60));
    let mut amira = sign_in(&server, "amira@example.com").await.0;
    let third = invite(&mut amira, "colin@example.com", "viewer").await;
    third.shows("Invitation created for colin@example.com.");
}

#[tokio::test]
async fn an_invitation_is_refused_with_try_again_while_the_limits_cannot_be_read() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let again = "The limits of this Organisation could not be read. Try again in a minute.";

    extension.limit(LimitsRule::Unreadable);
    let refused = invite(&mut amira, "vera@example.com", "viewer").await;
    assert_eq!(refused.status, 422);
    assert_eq!(problem(&refused).as_deref(), Some(again));

    // An Extension that does not answer is given up on. Expiry may ask too, which is given up on in the same way.
    extension.limit(LimitsRule::Hang);
    let mut asked = extension.limits_asked().len();
    let mut browser = amira.clone();
    let mut inviting =
        tokio::spawn(async move { invite(&mut browser, "vera@example.com", "viewer").await });
    let refused = soon(async {
        loop {
            tokio::select! {
                refused = &mut inviting => return refused.unwrap(),
                () = extension.until_limits_asked(asked + 1) => {
                    asked += 1;
                    server.clock.advance(LIMITS_WAIT);
                }
            }
        }
    })
    .await;
    assert_eq!(refused.status, 422);
    assert_eq!(problem(&refused).as_deref(), Some(again));

    extension.limit(LimitsRule::Are(Limits::default()));
    let page = amira.open("/members").await;
    assert!(!page.html.contains("vera@example.com"));
    let invited = invite(&mut amira, "vera@example.com", "viewer").await;
    invited.shows("Invitation created for vera@example.com.");
}

/// The Event that [`shop`] sends.
fn the_event() -> String {
    format!("/projects/1/issues/1/events/{}", event_id(1))
}

/// Sets up a server with `extension`, and has a Project send an Event and a Log on 2030-01-01.
async fn shop(extension: &std::sync::Arc<TestExtension>) -> (TestServer, Browser) {
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut amira, "Shop").await);
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    sdk.log(&[log(60.0, "Paid")]).await;
    until_processed(&mut amira, &sdk, 2).await;
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);
    (server, amira)
}

/// Midnight UTC at the start of `day`, such as "2030-01-05".
fn midnight(day: &str) -> Timestamp {
    format!("{day}T00:00:00Z").parse().unwrap()
}

/// Waits until expiry sleeps until `due`, and nothing else is due before.
async fn until_expiry_is_due(server: &TestServer, due: Timestamp) {
    let sleeps = async {
        while server.clock.upkeep_deadlines().first() != Some(&due) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(sleeps).await;
}

#[tokio::test]
async fn an_extension_sets_the_retention_periods_of_an_organisation_which_expiry_asks_each_time_it_runs()
 {
    let extension = TestExtension::new();
    let limits = Limits {
        event_days: Some(7),
        log_days: Some(3),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(limits));
    let (server, _) = shop(&extension).await;

    // Logs are kept 3 whole days after their own, and Events 7.
    server.clock.advance(4 * DAY - Duration::from_secs(1));
    until_expiry_is_due(&server, midnight("2030-01-05")).await;
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);
    let asked = extension.limits_asked().len();
    assert!(asked >= 1, "{asked}");
    server.clock.advance(Duration::from_secs(1));
    until_expiry_is_due(&server, midnight("2030-01-09")).await;
    assert_eq!(log_files(server.data_dir()), [""; 0]);
    assert_eq!(extension.limits_asked().len(), asked + 1);
    let mut amira = sign_in(&server, "amira@example.com").await.0;
    assert_eq!(amira.open(&the_event()).await.status, 200);

    // It now keeps Events for 30 days, which the next run asks.
    let longer = Limits {
        event_days: Some(30),
        ..limits
    };
    extension.limit(LimitsRule::Are(longer));
    server.clock.advance(4 * DAY);
    until_expiry_is_due(&server, midnight("2030-02-01")).await;
    assert_eq!(extension.limits_asked().len(), asked + 2);
    let mut amira = sign_in(&server, "amira@example.com").await.0;
    assert_eq!(amira.open(&the_event()).await.status, 200);
    server.clock.advance(23 * DAY);
    let mut amira = sign_in(&server, "amira@example.com").await.0;
    until_status(&mut amira, &the_event(), 404).await;
}

#[tokio::test]
async fn expiry_is_skipped_while_the_limits_cannot_be_read_and_never_runs_with_the_installations() {
    let extension = TestExtension::new();
    let limits = Limits {
        event_days: Some(30),
        log_days: Some(30),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(limits));
    let (server, _) = shop(&extension).await;
    server.clock.advance(6 * DAY);
    until_expiry_is_due(&server, midnight("2030-02-01")).await;
    let mut amira = sign_in(&server, "amira@example.com").await.0;

    // The installation's would have Events and Logs expire now.
    extension.limit(LimitsRule::Unreadable);
    let asked = extension.limits_asked().len();
    let settings = amira.open(SETTINGS).await;
    let typed = [("event_days", "5"), ("log_days", "5")];
    let saved = amira
        .submit(&settings, "Save Retention periods", &typed)
        .await;
    assert_eq!(saved.status, 200);
    let retried = server.clock.now() + Duration::from_secs(60);
    until_expiry_is_due(&server, retried).await;
    assert_eq!(extension.limits_asked().len(), asked + 1);
    assert_eq!(amira.open(&the_event()).await.status, 200);
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);

    // An Extension that does not answer is given up on in the same way.
    extension.limit(LimitsRule::Hang);
    server.clock.advance(Duration::from_secs(60));
    let retried = server.clock.now() + Duration::from_secs(60);
    soon(extension.until_limits_asked(asked + 2)).await;
    server.clock.advance(LIMITS_WAIT);
    until_expiry_is_due(&server, retried).await;
    assert_eq!(amira.open(&the_event()).await.status, 200);
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);

    // Once it answers again, what it says holds.
    extension.limit(LimitsRule::Are(limits));
    server.clock.advance(Duration::from_secs(60));
    until_expiry_is_due(&server, midnight("2030-02-01")).await;
    assert_eq!(extension.limits_asked().len(), asked + 3);
    assert_eq!(amira.open(&the_event()).await.status, 200);
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);
}

#[tokio::test]
async fn an_extension_whose_limits_hold_until_a_time_has_expiry_ask_again_then_also_on_an_idle_installation()
 {
    let extension = TestExtension::new();
    // Until 14:00 on 2030-01-03, Events and Logs are kept for 30 days, and from then on for a day.
    let changes_at: Timestamp = "2030-01-03T14:00:00Z".parse().unwrap();
    let longer = Limits {
        event_days: Some(30),
        log_days: Some(30),
        valid_until: Some(changes_at),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(longer));
    let (server, _) = shop(&extension).await;
    // Once the Log disk cap was checked, a minute after the Log came, expiry sleeps until then.
    server.clock.advance(Duration::from_secs(60));
    until_expiry_is_due(&server, changes_at).await;
    let asked = extension.limits_asked().len();
    let shorter = Limits {
        event_days: Some(1),
        log_days: Some(1),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(shorter));

    // Nothing is sent or stored meanwhile, and nothing goes a moment early.
    let early = changes_at - Duration::from_secs(1);
    server
        .clock
        .advance(Duration::try_from(server.clock.now().duration_until(early)).unwrap());
    let mut amira = sign_in(&server, "amira@example.com").await.0;
    assert_eq!(amira.open(&the_event()).await.status, 200);
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);
    assert_eq!(extension.limits_asked().len(), asked);

    // At the time, not at the next midnight, expiry asks again and what is now older goes.
    server.clock.advance(Duration::from_secs(1));
    soon(extension.until_limits_asked(asked + 1)).await;
    until_status(&mut amira, &the_event(), 404).await;
    let logs_gone = async {
        while !log_files(server.data_dir()).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(logs_gone).await;
    assert_eq!(server.clock.now(), changes_at);
}

#[tokio::test]
async fn an_extension_whose_limits_change_at_a_moment_it_could_not_foresee_says_so_and_expiry_asks_again_at_once()
 {
    let extension = TestExtension::new();
    let longer = Limits {
        event_days: Some(30),
        log_days: Some(30),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(longer));
    let (server, _) = shop(&extension).await;
    // Once the Log disk cap was checked, expiry sleeps until the Event and the Log expire, with nothing else to do.
    server.clock.advance(Duration::from_secs(60));
    until_expiry_is_due(&server, midnight("2030-02-01")).await;

    // At a moment that nothing foretold, someone changes what the Organisation keeps: 30 days until 15:00 today, and a
    // day from then on.
    server
        .clock
        .advance(2 * DAY + 9 * HOUR + Duration::from_secs(17 * 60));
    let changes_at: Timestamp = "2030-01-03T15:00:00Z".parse().unwrap();
    extension.limit(LimitsRule::Are(Limits {
        valid_until: Some(changes_at),
        ..longer
    }));
    let asked = extension.limits_asked().len();
    let core = extension.core();
    let said = core.write(|change| {
        change.limits_changed(1);
        Ok::<_, warder::storage::Error>(())
    });
    said.await.unwrap();
    soon(extension.until_limits_asked(asked + 1)).await;
    until_expiry_is_due(&server, changes_at).await;
    let shorter = Limits {
        event_days: Some(1),
        log_days: Some(1),
        ..Limits::default()
    };
    extension.limit(LimitsRule::Are(shorter));

    // Nothing goes a moment early.
    let early = changes_at - Duration::from_secs(1);
    server
        .clock
        .advance(Duration::try_from(server.clock.now().duration_until(early)).unwrap());
    let mut amira = sign_in(&server, "amira@example.com").await.0;
    assert_eq!(amira.open(&the_event()).await.status, 200);
    assert_eq!(log_files(server.data_dir()), ["p1-d2030-01-01.sqlite3"]);

    // At the time, what is now older goes.
    server.clock.advance(Duration::from_secs(1));
    until_status(&mut amira, &the_event(), 404).await;
    let logs_gone = async {
        while !log_files(server.data_dir()).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(logs_gone).await;
    assert_eq!(server.clock.now(), changes_at);
}

#[tokio::test]
async fn an_extension_whose_limits_hold_only_a_moment_has_expiry_ask_again_at_most_once_a_minute() {
    let extension = TestExtension::new();
    // Each answer holds for a second from when it is given, which would wake expiry again and again.
    let held = Limits {
        event_days: Some(30),
        log_days: Some(30),
        ..Limits::default()
    };
    extension.limit(LimitsRule::HoldFor(held, SignedDuration::from_secs(1)));
    let (server, _) = shop(&extension).await;
    server.clock.advance(Duration::from_secs(60));
    let now = server.clock.now();
    let first = soon(async {
        loop {
            match server.clock.upkeep_deadlines().first() {
                Some(due) if *due > now => return *due,
                _ => tokio::task::yield_now().await,
            }
        }
    })
    .await;
    assert_eq!(first, now + Duration::from_secs(1));

    // Once it has run for that, the next run for an answer is a minute after it, not a second.
    let asked = extension.limits_asked().len();
    server
        .clock
        .advance(Duration::try_from(server.clock.now().duration_until(first)).unwrap());
    soon(extension.until_limits_asked(asked + 1)).await;
    until_expiry_is_due(&server, first + Duration::from_secs(60)).await;
}

#[tokio::test]
async fn a_run_a_moment_before_an_answers_valid_until_leaves_it_where_it_is() {
    let extension = TestExtension::new();
    let changes_at: Timestamp = "2030-01-01T00:05:00Z".parse().unwrap();
    extension.limit(LimitsRule::Are(Limits {
        event_days: Some(30),
        log_days: Some(30),
        valid_until: Some(changes_at),
        ..Limits::default()
    }));
    let (server, _) = shop(&extension).await;
    server.clock.advance(Duration::from_secs(60));
    until_expiry_is_due(&server, changes_at).await;

    // A second before, something else has expiry run: the answer is asked again, and holds until 00:05 still.
    let early = changes_at - Duration::from_secs(1);
    server
        .clock
        .advance(Duration::try_from(server.clock.now().duration_until(early)).unwrap());
    let asked = extension.limits_asked().len();
    let core = extension.core();
    let said = core.write(|change| {
        change.limits_changed(1);
        Ok::<_, warder::storage::Error>(())
    });
    said.await.unwrap();
    soon(extension.until_limits_asked(asked + 1)).await;
    until_expiry_is_due(&server, changes_at).await;
}
