//! Email Channels: who they send to, how that follows the Members, and what becomes of them when a mail server fails.

use crate::{
    alerting::{MINUTE, PAGE, Team},
    self_health::{open_self_health, section},
    support::{
        browser::{Browser, Page},
        internet::Internet,
        mail::{Email, Encryption, MailServer},
        people::{PASSWORD, accept, row_of},
    },
};

/// Lets `email` join as `name` with `role`, through an Invitation that `mail` gets, and returns their browser.
pub async fn join_by_email(
    team: &mut Team,
    mail: &mut MailServer,
    (name, email): (&str, &str),
    role: &str,
) -> Browser {
    let members = team.browser.open("/members").await;
    let fields = [("email", email), ("role", role)];
    let sent = team
        .browser
        .submit(&members, "Send Invitation", &fields)
        .await;
    sent.shows("Invitation emailed to");
    let link = mail.next().await.link();
    let link = link.strip_prefix(team.server.origin()).unwrap();
    let (browser, page) = accept(&team.server, link, name).await;
    page.shows("<h1>Dashboard</h1>");
    browser
}

/// The value of the option of the list called `name` on `page` whose text starts with `text`.
#[track_caller]
fn option(page: &Page, name: &str, text: &str) -> String {
    let start = format!("name=\"{name}\"");
    let list = page.html.split_once(&start).unwrap().1;
    let list = list.split("</select>").next().unwrap();
    let options = list.split("<option value=\"").skip(1);
    let mut found = options.filter_map(|option| {
        let (value, rest) = option.split_once('"')?;
        let text_of = rest.split_once('>')?.1;
        text_of.starts_with(text).then(|| value.to_owned())
    });
    found
        .next()
        .unwrap_or_else(|| panic!("no {text} in {list}"))
}

/// A row on the page of Channels.
pub fn row(page: &str, name: &str) -> String {
    let rows = page.split("<li>").skip(1);
    let mut rows = rows.filter(|row| row.contains(&format!("<b>{name}</b>")));
    rows.next()
        .unwrap_or_else(|| panic!("no {name} in {page}"))
        .split("</li>")
        .next()
        .unwrap()
        .to_owned()
}

impl Team {
    /// Adds an email Channel called `name` with what is in `fields`.
    pub async fn add_email(&mut self, name: &str, fields: &[(&str, &str)]) -> Page {
        let page = self.browser.open(PAGE).await;
        let fields = [&[("name", name)], fields].concat();
        self.browser
            .submit(&page, "Add email Channel", &fields)
            .await
    }

    /// Adds an email Channel called `name` to the Member who is called `member`.
    pub async fn email_member(&mut self, name: &str, member: &str) -> Page {
        let page = self.browser.open(PAGE).await;
        let chosen = option(&page, "member", member);
        let fields = [("to", "member"), ("member", chosen.as_str())];
        let added = self.add_email(name, &fields).await;
        added.shows("The Channel was added.");
        added
    }

    /// Sends an Event of a new Issue called `title`, and lets the minute pass after which its Notification is sent.
    pub async fn email_about(&mut self, title: &str) {
        let due = self.server.clock.now() + MINUTE;
        self.send(title).await;
        // By when it is due, as one that was sent before is listed until what came of it is stored.
        let due = due.strftime("%-d %b %Y, %H:%M UTC");
        let waits = format!("1 Notification with 1 Issue waits. The next is due {due}.");
        self.until_waiting(&waits).await;
        self.server.clock.advance(MINUTE);
    }
}

/// A Team whose server sends email through `mail`, with Hana, a Viewer, whose browser it returns too.
async fn team_with_hana(mail: &mut MailServer) -> (Team, Browser) {
    let mut team = Team::start_with(Some(mail)).await;
    let hana = join_by_email(&mut team, mail, ("Hana Ito", "hana@example.com"), "viewer").await;
    (team, hana)
}

/// Moves whoever is signed in in `browser` to the address `to`, through the link that `mail` gets.
async fn move_to(team: &Team, browser: &mut Browser, mail: &mut MailServer, to: &str) {
    let account = browser.open("/account").await;
    let typed = [("email", to), ("password", PASSWORD)];
    browser.submit(&account, "Email me a link", &typed).await;
    let link = mail.next().await.link();
    let link = link.strip_prefix(team.server.origin()).unwrap();
    let confirm = browser.open(link).await;
    let moved = browser.submit(&confirm, "Use this address", &[]).await;
    moved.shows(&format!("Your address is now {to}."));
    // The old address is told.
    mail.next().await;
}

#[tokio::test]
async fn a_member_gets_notifications_by_email_and_a_title_cannot_add_headers() {
    let mut mail = MailServer::start();
    let (mut team, _) = team_with_hana(&mut mail).await;
    let added = team.email_member("Hana’s inbox", "Hana Ito").await;
    let added = row(&added.html, "Hana’s inbox");
    assert!(added.contains(">Email</span>"), "{added}");
    assert!(added.contains("Hana Ito, hana@example.com"), "{added}");
    team.add_rule("Everything", &[("channel-2", "on")]).await;

    let title = "Card declined\r\nBcc: mallory@example.com\r\n\r\n<b>now</b>";
    team.email_about(title).await;
    let email: Email = mail.next().await;
    assert_eq!(email.recipient, "hana@example.com");
    assert_eq!(email.to, "hana@example.com");
    assert_eq!(email.from, "warder@example.com");
    assert!(!email.raw.contains("\r\nBcc:"), "{}", email.raw);
    // The header may be folded, which turns spaces into one.
    let subject: Vec<_> = email.subject.split_whitespace().collect();
    let expected = "New Issue in Shop: Card declined Bcc: mallory@example.com <b>now</b>";
    assert_eq!(subject.join(" "), expected);
    let origin = team.server.origin();
    for line in [
        "1 Issue in Shop",
        "New Issue: Card declined  Bcc: mallory@example.com    <b>now</b>",
        &format!("{origin}/projects/1/issues/1"),
    ] {
        assert!(email.text.contains(line), "{}", email.text);
    }
    assert!(email.raw.contains("Auto-Submitted: auto-generated"));

    // A test is one email.
    let page = team.browser.open(PAGE).await;
    let tested = team
        .browser
        .submit(&page, "Send test to Hana’s inbox", &[])
        .await;
    let test = mail.next().await;
    assert_eq!(
        (&*test.recipient, &*test.subject),
        ("hana@example.com", "Test from Warder for Shop")
    );
    assert!(
        test.text.contains("Notifications of Shop arrive here."),
        "{}",
        test.text
    );
    assert!(row(&tested.html, "Hana’s inbox").contains("The test was delivered"));
    team.until_idle().await;
    assert!(mail.is_empty());
}

#[tokio::test]
async fn typing_a_members_address_picks_them_and_their_emails_follow_them() {
    let mut mail = MailServer::start();
    let (mut team, mut hana) = team_with_hana(&mut mail).await;
    let typed = [("to", "address"), ("email", " Oncall@Example.com ")];
    team.add_email("Mailbox", &typed)
        .await
        .shows("The Channel was added.");
    let typed = [("to", "address"), ("email", "HANA@example.com")];
    let added = team.add_email("Typed", &typed).await;
    assert!(row(&added.html, "Mailbox").contains("To oncall@example.com"));
    assert!(row(&added.html, "Typed").contains("To Hana Ito, hana@example.com"));
    // What is wrong is said beside the field.
    let typed = [("to", "address"), ("email", "oncall")];
    let refused = team.add_email("Wrong", &typed).await;
    assert_eq!(refused.status, 422);
    assert!(
        refused
            .html
            .contains("Enter an email address, such as name@example.com.")
    );
    team.add_rule("Everything", &[("channel-2", "on"), ("channel-3", "on")])
        .await;

    move_to(&team, &mut hana, &mut mail, "hana.ito@example.com").await;
    let page = team.browser.open(PAGE).await;
    assert!(row(&page.html, "Typed").contains("To Hana Ito, hana.ito@example.com"));
    team.email_about("Card declined").await;
    let mut to: Vec<_> = [mail.next().await, mail.next().await]
        .into_iter()
        .map(|email| email.recipient)
        .collect();
    to.sort();
    assert_eq!(to, ["hana.ito@example.com", "oncall@example.com"]);

    // Another recipient can be chosen.
    let page = team.browser.open(PAGE).await;
    let changing = Page {
        html: row(&page.html, "Mailbox"),
        ..page
    };
    let typed = [("to", "address"), ("email", "desk@example.com")];
    let saved = team.browser.submit(&changing, "Save Channel", &typed).await;
    saved.shows("The Channel was saved.");
    assert!(row(&saved.html, "Mailbox").contains("To desk@example.com"));
    team.until_idle().await;
    assert!(mail.is_empty());
}

#[tokio::test]
async fn whoever_removes_a_member_sees_their_channels_which_stop_at_once() {
    let mut mail = MailServer::start();
    let (mut team, _) = team_with_hana(&mut mail).await;
    team.email_member("Hana’s inbox", "Hana Ito").await;
    team.add_rule("Everything", &[("channel-2", "on")]).await;
    team.send("Card declined").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;

    let members = team.browser.open("/members").await;
    let hana = row_of(&members, "hana@example.com");
    let confirm = hana.html.split("Remove Member").next().unwrap();
    let confirm = confirm.rsplit("<form").next().unwrap();
    assert!(
        confirm.contains("1 Channel sends to Hana Ito. It stops at once."),
        "{confirm}"
    );
    assert!(
        confirm.contains("<td>Hana’s inbox</td><td>Shop</td>"),
        "{confirm}"
    );
    let removed = team.browser.submit(&hana, "Remove Member", &[]).await;
    removed.shows("1 Channel needs a new recipient:");
    removed.shows("href=\"/projects/1/notifications\">Hana’s inbox (Shop)</a>");

    // What waited is not sent, and nothing more is.
    let page = team.browser.open(PAGE).await;
    let channel = row(&page.html, "Hana’s inbox");
    assert!(channel.contains("To Hana Ito, former Member"), "{channel}");
    assert!(
        channel.contains("<b>Needs a new recipient.</b> Hana Ito is no longer a Member"),
        "{channel}"
    );
    assert!(!channel.contains("Send test"), "{channel}");
    assert!(!channel.contains("waits"), "{channel}");
    team.server.clock.advance(MINUTE);
    team.send("Out of stock").await;
    team.until_listed("Out of stock").await;
    team.server.clock.advance(MINUTE);
    team.until_idle().await;
    assert!(mail.is_empty());

    // Once it has another, it sends again.
    let changing = Page {
        html: row(&page.html, "Hana’s inbox"),
        ..page
    };
    let typed = [("to", "address"), ("email", "desk@example.com")];
    let saved = team.browser.submit(&changing, "Save Channel", &typed).await;
    assert!(!row(&saved.html, "Hana’s inbox").contains("Needs a new recipient"));
    team.email_about("Timed out").await;
    assert_eq!(mail.next().await.recipient, "desk@example.com");
}

#[tokio::test]
async fn a_member_turns_off_the_organisations_notification_emails_but_not_those_about_security() {
    let mut mail = MailServer::start();
    let (mut team, mut hana) = team_with_hana(&mut mail).await;
    team.email_member("Hana’s inbox", "Hana Ito").await;
    team.add_rule("Everything", &[("channel-2", "on")]).await;
    team.send("Card declined").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;

    let account = hana.open("/account").await;
    let section = account.section("Notification emails").unwrap();
    assert!(
        section.contains("Email me the Notifications of Acme & Sons"),
        "{section}"
    );
    assert!(
        section.contains("Channels that email you: Hana’s inbox (Shop)"),
        "{section}"
    );
    let (action, mut fields) = account.form("Save choice");
    assert_eq!(fields.remove("emails").as_deref(), Some("on"));
    let saved = hana.post(&action, &fields).await;
    saved.shows("You no longer get the Notifications of Acme &#38; Sons by email.");
    assert!(!saved.form("Save choice").1.contains_key("emails"));

    let page = team.browser.open(PAGE).await;
    let channel = row(&page.html, "Hana’s inbox");
    assert!(
        channel.contains("<b>Turned off by the Member.</b> Hana Ito turned off"),
        "{channel}"
    );
    assert!(
        !channel.contains("Send test") && !channel.contains("waits"),
        "{channel}"
    );
    team.server.clock.advance(MINUTE);
    team.send("Out of stock").await;
    team.until_listed("Out of stock").await;
    team.server.clock.advance(MINUTE);
    team.until_idle().await;
    assert!(mail.is_empty());

    // Emails about security still arrive.
    let mut visitor = Browser::new(&team.server);
    let forgot = visitor.open("/password").await;
    visitor
        .submit(&forgot, "Email me a link", &[("email", "hana@example.com")])
        .await;
    assert_eq!(mail.next().await.subject, "Reset your Warder password");

    let account = hana.open("/account").await;
    let saved = hana
        .submit(&account, "Save choice", &[("emails", "on")])
        .await;
    saved.shows("You get the Notifications of Acme &#38; Sons by email again.");
    team.email_about("Timed out").await;
    assert_eq!(mail.next().await.recipient, "hana@example.com");
}

/// A mail server of a Channel's own, with TLS from the start, at `smtp.example.com` in `internet`.
pub fn own_mail_server(internet: &Internet) -> MailServer {
    let tls = internet.certificate("smtp.example.com");
    let mail = MailServer::start_encrypted_by(Encryption::Tls, tls, String::new());
    internet.name("smtp.example.com", &[&["93.184.215.25"]]);
    internet.place_at("93.184.215.25:465", mail.address());
    mail
}

/// The SMTP server of a Channel, with the user name and the password that [`own_mail_server`] wants.
pub const OWN_SMTP: &str =
    "smtps://warder:open%20sesame%2042@smtp.example.com/?from=alerts@example.com";

#[tokio::test]
async fn a_channel_sends_through_its_own_smtp_server_which_stops_it_on_a_permanent_failure() {
    let mut mail = MailServer::start();
    let mut team = Team::start_with(Some(&mail)).await;
    let mut own = own_mail_server(&team.internet);
    let typed = [
        ("to", "address"),
        ("email", "oncall@example.com"),
        ("smtp", OWN_SMTP),
    ];
    let added = team.add_email("Own", &typed).await;
    added.shows("The Channel was added.");
    assert!(row(&added.html, "Own").contains("To oncall@example.com, through its own SMTP server"));
    assert!(!added.html.contains("sesame") && !added.html.contains("@smtp.example.com/"));
    team.add_rule("Everything", &[("channel-2", "on")]).await;

    team.email_about("Card declined").await;
    let email = own.next().await;
    assert_eq!(
        (&*email.sender, &*email.recipient),
        ("alerts@example.com", "oncall@example.com")
    );
    assert_eq!(email.from, "alerts@example.com");
    assert!(own.was_told("AUTH"));
    assert!(
        team.internet
            .looked_up()
            .contains(&"smtp.example.com".to_owned())
    );
    assert!(
        email.text.contains("New Issue: Card declined"),
        "{}",
        email.text
    );

    // "Not now" pauses it.
    own.reply("RCPT", "451 4.3.0 Try again later");
    team.email_about("Out of stock").await;
    let at = team.until_sleeps_for(2.0, 2.5).await;
    let page = team.browser.open(PAGE).await;
    let paused = row(&page.html, "Own");
    assert!(
        paused.contains("The mail server refused the recipient with the code 451."),
        "{paused}"
    );
    // Any permanent failure stops it, and the Owners and Admins are told once.
    own.reply("RCPT", "550 5.1.1 No such user");
    team.advance_to(at);
    let told = mail.next().await;
    assert_eq!(told.recipient, "amira@example.com");
    assert_eq!(told.subject, "The Channel Own of Shop was stopped");
    assert!(
        told.text
            .contains("The mail server refused the recipient with the code 550."),
        "{}",
        told.text
    );
    let page = team.browser.open(PAGE).await;
    let stopped = row(&page.html, "Own");
    assert!(stopped.contains(">Stopped</span>"), "{stopped}");
    // Only to drop what waits once it waited a day.
    team.until_sleeps_for(86_000.0, 86_400.0).await;
    assert!(mail.is_empty() && own.is_empty());
}

#[tokio::test]
async fn without_a_mail_server_an_email_channel_needs_its_own() {
    let mut team = Team::start().await;
    let own = own_mail_server(&team.internet);
    let typed = [("to", "address"), ("email", "oncall@example.com")];
    let refused = team.add_email("Own", &typed).await;
    assert_eq!(refused.status, 422);
    assert!(
        refused.html.contains(
            "This server cannot send email itself. Enter an SMTP server for this Channel."
        )
    );
    for (smtp, why) in [
        (
            "https://smtp.example.com",
            "Enter an address such as smtps://",
        ),
        (
            "smtp://warder:hunter2x@smtp.example.com/?from=alerts@example.com",
            "A password is only sent encrypted.",
        ),
        (
            "smtps://smtp.example.com/",
            "Add the address that emails come from",
        ),
    ] {
        let typed = [
            ("to", "address"),
            ("email", "oncall@example.com"),
            ("smtp", smtp),
        ];
        let refused = team.add_email("Own", &typed).await;
        assert_eq!(refused.status, 422, "{smtp}");
        assert!(refused.html.contains(why), "{smtp}: {}", refused.html);
        assert!(!refused.html.contains("hunter2x"));
    }
    let typed = [
        ("to", "address"),
        ("email", "oncall@example.com"),
        ("smtp", OWN_SMTP),
    ];
    team.add_email("Own", &typed)
        .await
        .shows("The Channel was added.");
    drop(own);
}

#[tokio::test]
async fn when_the_installations_mail_server_fails_every_notification_email_waits_and_one_tests_it()
{
    let mut mail = MailServer::start();
    let (mut team, _) = team_with_hana(&mut mail).await;
    for name in ["Desk", "Desk too"] {
        let typed = [("to", "address"), ("email", "stuck@example.com")];
        team.add_email(name, &typed)
            .await
            .shows("The Channel was added.");
    }
    team.email_member("Hana’s inbox", "Hana Ito").await;
    let typed = [("to", "address"), ("email", "gone@example.com")];
    team.add_email("Gone", &typed)
        .await
        .shows("The Channel was added.");
    let all = [
        "channel-1",
        "channel-2",
        "channel-3",
        "channel-4",
        "channel-5",
    ];
    let all: Vec<_> = all.into_iter().map(|channel| (channel, "on")).collect();
    team.add_rule("Everything", &all).await;
    mail.reply_to("stuck@example.com", None);
    mail.reply_to("gone@example.com", Some("550 5.1.1 No such user"));

    team.send("Card declined").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;
    team.server.clock.advance(MINUTE);
    // Other Channels send on time.
    team.receiver.next().await;
    // The Project's share of the places for emails hangs, and a reset does not wait for any of them.
    let hangs = async {
        while mail.told_recipient("stuck@example.com") < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    crate::support::soon(hangs).await;
    let mut visitor = Browser::new(&team.server);
    let forgot = visitor.open("/password").await;
    visitor
        .submit(
            &forgot,
            "Email me a link",
            &[("email", "amira@example.com")],
        )
        .await;
    assert_eq!(mail.next().await.subject, "Reset your Warder password");
    assert_eq!(mail.told_recipient("stuck@example.com"), 2);

    // Its failures pause every email through it, but no Channel fails.
    team.server
        .clock
        .advance(std::time::Duration::from_secs(10));
    let at = team.until_sleeps_for(4.0, 5.0).await;
    let page = team.browser.open(PAGE).await;
    for name in ["Desk", "Hana’s inbox", "Gone"] {
        let waits = row(&page.html, name);
        assert!(waits.contains("as every email through this server’s mail server does.</b> The mail server failed: The receiver took longer than 10 seconds."), "{waits}");
        assert!(waits.contains(">Paused</span>"), "{waits}");
    }
    assert!(row(&page.html, "On call").contains(">On</span>"));
    let health = open_self_health(&mut team.browser).await;
    let notifications = section(&health, "Notifications");
    let fails = "The mail server failed 2 times in a row, so every Notification email waits until 1 Jan 2030, \
        00:01 UTC. The last time: The receiver took longer than 10 seconds.";
    assert_eq!(notifications, fails);
    let dashboard = team.browser.open("/").await;
    dashboard.shows("Self-health needs attention.</b> The mail server fails.");

    // Then one email tests it, and the rest follow. Only a refusal of the recipient stops a Channel.
    mail.recover();
    mail.reply_to("gone@example.com", Some("550 5.1.1 No such user"));
    team.advance_to(at);
    let mut got = Vec::new();
    for _ in 0..4 {
        let email = mail.next().await;
        got.push((email.recipient, email.subject));
    }
    got.sort();
    let new = "New Issue in Shop: Card declined".to_owned();
    assert_eq!(
        got,
        [
            (
                "amira@example.com".to_owned(),
                "The Channel Gone of Shop was stopped".to_owned()
            ),
            ("hana@example.com".to_owned(), new.clone()),
            ("stuck@example.com".to_owned(), new.clone()),
            ("stuck@example.com".to_owned(), new),
        ]
    );
    let page = team.browser.open(PAGE).await;
    let gone = row(&page.html, "Gone");
    assert!(
        gone.contains("The mail server refused the recipient with the code 550."),
        "{gone}"
    );
    assert!(gone.contains(">Stopped</span>"), "{gone}");
    for name in ["Desk", "Desk too", "Hana’s inbox"] {
        assert!(row(&page.html, name).contains(">On</span>"), "{name}");
    }
    let health = open_self_health(&mut team.browser).await;
    assert_eq!(
        section(&health, "Notifications"),
        "Nothing holds them back."
    );
    // Only to drop what waits for the stopped one once it waited a day.
    team.until_sleeps_for(86_000.0, 86_400.0).await;
    assert!(mail.is_empty());
}
