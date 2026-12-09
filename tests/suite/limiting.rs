//! What an Extension says of each Organisation (ADRs 0017 and 0018): who is an Operator, and its limits, which expiry and
//! Invitations follow.

use std::time::Duration;

use warder::extension::{LIMITS_WAIT, Limits};

use crate::{
    self_health::open_self_health,
    support::{
        browser::{Browser, Page},
        extension::{LimitsRule, TestExtension},
        people::{invite, join, set_up, sign_in},
        server::TestServer,
        soon,
    },
};

const HOUR: Duration = Duration::from_secs(60 * 60);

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
    assert_eq!(extension.limits_asked(), [1]);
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
    assert_eq!(extension.limits_asked(), [1; 4]);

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

    // An Extension that does not answer is given up on.
    extension.limit(LimitsRule::Hang);
    let asked = extension.limits_asked().len();
    let mut browser = amira.clone();
    let inviting =
        tokio::spawn(async move { invite(&mut browser, "vera@example.com", "viewer").await });
    soon(extension.until_limits_asked(asked + 1)).await;
    server.clock.advance(LIMITS_WAIT);
    let refused = soon(inviting).await.unwrap();
    assert_eq!(refused.status, 422);
    assert_eq!(problem(&refused).as_deref(), Some(again));

    extension.limit(LimitsRule::Are(Limits::default()));
    let page = amira.open("/members").await;
    assert!(!page.html.contains("vera@example.com"));
    let invited = invite(&mut amira, "vera@example.com", "viewer").await;
    invited.shows("Invitation created for vera@example.com.");
}
