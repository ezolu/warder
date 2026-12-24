//! Where many Organisations share the installation's mail server, an address that is no Member's confirms before it gets
//! anything, and its reader can stop the emails without signing in (ADR 0023).

use std::{sync::Arc, time::Duration};

use serde_json::json;
use warder::extension::{Created, Limits, Owner};

use crate::{
    emails::{OWN_SMTP, own_mail_server, row},
    organisations::new_owner,
    support::{
        browser::{Browser, Page},
        extension::{LimitsRule, TestExtension},
        internet::Internet,
        mail::{Email, MailServer},
        people::{accept, row_of, sign_in},
        sdk::{Sdk, event_id, open_until_it_shows},
        server::TestServer,
        soon,
    },
};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A server that holds many Organisations, with Acme, whose Owner Amira is signed in, and its Project Shop.
struct Acme {
    server: TestServer,
    mail: MailServer,
    extension: Arc<TestExtension>,
    internet: Internet,
    acme: Created,
    amira: Browser,
    sdk: Sdk,
    sent: usize,
}

impl Acme {
    async fn start() -> Self {
        let internet = Internet::new();
        let mail = MailServer::start();
        let extension = TestExtension::of_many();
        let outbound = internet.outbound("", false);
        let server =
            TestServer::start_with_outbound_mail_and_extension(outbound, &mail, extension.clone())
                .await;
        let owner = new_owner("Amira Khan", "amira@example.com");
        let core = extension.core();
        let acme = core
            .create_organisation("Acme & Sons", owner)
            .await
            .unwrap();
        let (mut amira, _) = sign_in(&server, "amira@example.com").await;
        let projects = amira.open(&of(&acme, "/projects")).await;
        let shop = amira
            .submit(&projects, "Create Project", &[("name", "Shop")])
            .await;
        let sdk = Sdk::new(&shop);
        Self {
            server,
            mail,
            extension,
            internet,
            acme,
            amira,
            sdk,
            sent: 0,
        }
    }

    /// The page of the Channels of the Project with the id `project`.
    fn channels(&self, project: i64) -> String {
        of(&self.acme, &format!("/projects/{project}/notifications"))
    }

    /// Adds an email Channel called `name` to the first Project, with what is in `fields`.
    async fn add_email(&mut self, name: &str, fields: &[(&str, &str)]) -> Page {
        self.add_email_to(1, name, fields).await
    }

    async fn add_email_to(&mut self, project: i64, name: &str, fields: &[(&str, &str)]) -> Page {
        let page = self.amira.open(&self.channels(project)).await;
        let fields = [&[("name", name)], fields].concat();
        self.amira.submit(&page, "Add email Channel", &fields).await
    }

    /// Adds an email Channel called `name` to `address`, which is asked to confirm, and returns the request.
    async fn ask(&mut self, name: &str, address: &str) -> Email {
        let added = self
            .add_email(name, &[("to", "address"), ("email", address)])
            .await;
        added.shows("The address was asked to confirm.");
        let request = self.mail.next().await;
        assert_eq!(request.recipient, address);
        request
    }

    /// Adds an Alert rule for new Issues to the Channels with the ids `channels` of the Project with the id `project`.
    async fn add_rule(&mut self, project: i64, channels: &[i64]) {
        let page = self.amira.open(&self.channels(project)).await;
        let boxes: Vec<String> = channels.iter().map(|id| format!("channel-{id}")).collect();
        let mut fields: Vec<(&str, &str)> = boxes.iter().map(|it| (it.as_str(), "on")).collect();
        fields.push(("name", "Everything"));
        let added = self
            .amira
            .submit(&page, "Save new Alert rule", &fields)
            .await;
        added.shows("The Alert rule was saved.");
    }

    /// Sends an Event of a new Issue called `title` with `sdk`, waits until `waiting` Channels of the Project with the id
    /// `project` have a Notification waiting, and lets the minute pass after which they are sent.
    async fn notify(&mut self, sdk: &Sdk, project: i64, title: &str, waiting: usize) {
        self.sent += 1;
        let event = json!({ "message": title, "fingerprint": [title] });
        sdk.capture(&event_id(self.sent), &event).await;
        let page = self.channels(project);
        let gathered = async {
            loop {
                let html = self.amira.open(&page).await.html;
                if html.matches("1 Notification with 1 Issue waits.").count() == waiting {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        soon(gathered).await;
        self.server.clock.advance(MINUTE);
    }

    /// Waits until the server sleeps for nothing.
    async fn until_idle(&self) {
        let idle = async {
            while !self.server.clock.deadlines().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(idle).await;
    }

    /// The row of the Channel called `name` on the page of the Channels of the first Project.
    async fn row(&mut self, name: &str) -> Page {
        let page = self.amira.open(&self.channels(1)).await;
        row(&page, name)
    }
}

/// The address of `address` in the Organisation `created`.
fn of(created: &Created, address: &str) -> String {
    format!("/o/{}{address}", created.public_id)
}

/// Every link in `email`, without the server's origin, each on a line of its own.
fn links(server: &TestServer, email: &Email) -> Vec<String> {
    let lines = email.text.lines().map(str::trim);
    let links = lines.filter(|line| line.starts_with("http"));
    links
        .map(|link| link.strip_prefix(server.origin()).unwrap().to_owned())
        .collect()
}

/// The link to stop the emails in `email`.
#[track_caller]
fn stop_link(server: &TestServer, email: &Email) -> String {
    let links = links(server, email);
    let mut links = links
        .into_iter()
        .filter(|it| it.starts_with("/emails/stop/"));
    links
        .next()
        .unwrap_or_else(|| panic!("no link to stop in {}", email.text))
}

#[tokio::test]
async fn another_address_gets_nothing_until_its_reader_presses_the_button_on_the_page_of_the_link()
{
    let mut acme = Acme::start().await;
    let request = acme.ask("Agency", "alerts@example.net").await;
    assert_eq!(request.subject, "Confirm Notifications from Warder");
    // It names who asked by their address, and nothing that the Organisation chose.
    assert!(
        request.text.contains("amira@example.com asked"),
        "{}",
        request.text
    );
    for chosen in ["Acme", "Sons", "Shop", "Agency"] {
        assert!(
            !request.text.contains(chosen),
            "{chosen} in {}",
            request.text
        );
        assert!(!request.subject.contains(chosen));
    }
    let [confirm, stop] = &links(&acme.server, &request)[..] else {
        panic!("{}", request.text);
    };
    assert!(confirm.starts_with("/emails/confirm/"), "{confirm}");
    assert!(stop.starts_with("/emails/stop/"), "{stop}");
    let waiting = acme.row("Agency").await;
    assert!(
        waiting.html.contains("Waiting for confirmation."),
        "{waiting}"
    );
    assert!(
        waiting.html.contains(
            "amira@example.com asked 1 Jan 2030, 00:00 UTC, and the link works until 8 Jan 2030"
        ),
        "{waiting}"
    );
    assert!(!waiting.html.contains("Send test"), "{waiting}");
    assert!(
        waiting.html.contains("It can be asked again 2 Jan 2030"),
        "{waiting}"
    );

    // Nothing is sent to it, tests neither.
    acme.add_email("Amira", &[("to", "member")])
        .await
        .shows("The Channel was added.");
    acme.add_rule(1, &[1, 2]).await;
    let sdk = acme.sdk.clone();
    acme.notify(&sdk, 1, "Card declined", 1).await;
    assert_eq!(acme.mail.next().await.recipient, "amira@example.com");
    let page = acme.amira.open(&acme.channels(1)).await;
    let (_, mut test) = page.form("Send test to Amira");
    let token = test.remove("form_token").unwrap();
    let action = of(&acme.acme, "/projects/1/channels/1/test");
    let fields = [("form_token".to_owned(), token)].into();
    assert_eq!(acme.amira.post(&action, &fields).await.status, 200);
    acme.until_idle().await;
    assert!(acme.mail.is_empty());

    // Mail scanners open links, which changes nothing.
    let mut reader = Browser::new(&acme.server);
    for _ in 0..2 {
        let page = reader.open(confirm).await;
        page.shows_heading("Get Notifications from Acme & Sons?");
        page.shows_words("amira@example.com wants to send");
        assert!(page.offers("Yes, send them"));
        reader
            .open(stop)
            .await
            .shows("Stop emails from Acme &#38; Sons?");
    }
    assert!(
        acme.row("Agency")
            .await
            .html
            .contains("Waiting for confirmation.")
    );
    let page = reader.open(confirm).await;
    let confirmed = reader.submit(&page, "Yes, send them", &[]).await;
    confirmed.shows("You’re confirmed");
    confirmed.shows_words("now go to alerts@example.net");
    // It worked once.
    let used = reader.open(confirm).await;
    assert_eq!(used.status, 410);
    assert!(used.html.contains("This link no longer works"));

    let agency = acme.row("Agency").await;
    assert!(!agency.html.contains("Waiting"), "{agency}");
    let page = acme.amira.open(&acme.channels(1)).await;
    acme.amira.submit(&page, "Send test to Agency", &[]).await;
    let test = acme.mail.next().await;
    assert_eq!(test.recipient, "alerts@example.net");
    assert_eq!(&stop_link(&acme.server, &test), stop);
    acme.notify(&sdk, 1, "Card expired", 2).await;
    let mut to: Vec<_> = [acme.mail.next().await, acme.mail.next().await].into();
    to.sort_by(|one, other| one.recipient.cmp(&other.recipient));
    assert_eq!(to[0].recipient, "alerts@example.net");
    assert_eq!(&stop_link(&acme.server, &to[0]), stop);
    // A Member's emails have no such link.
    assert!(!to[1].text.contains("/emails/stop/"), "{}", to[1].text);
}

#[tokio::test]
async fn a_confirmation_covers_every_project_of_the_organisation_and_no_other() {
    let mut acme = Acme::start().await;
    let request = acme.ask("Agency", "alerts@example.net").await;
    let confirm = &links(&acme.server, &request)[0];
    let mut reader = Browser::new(&acme.server);
    let page = reader.open(confirm).await;
    reader.submit(&page, "Yes, send them", &[]).await;

    let projects = acme.amira.open(&of(&acme.acme, "/projects")).await;
    let till = acme
        .amira
        .submit(&projects, "Create Project", &[("name", "Till")])
        .await;
    let typed = [("to", "address"), ("email", "alerts@example.net")];
    let added = acme.add_email_to(2, "Agency too", &typed).await;
    added.shows("The Channel was added.");
    assert!(!row(&added, "Agency too").html.contains("Waiting"));
    acme.add_rule(2, &[2]).await;
    acme.notify(&Sdk::new(&till), 2, "Till is stuck", 1).await;
    assert_eq!(acme.mail.next().await.recipient, "alerts@example.net");

    // Amira's other Organisation has to ask for itself.
    let core = acme.extension.core();
    let globex = core.create_organisation("Globex", Owner::User(acme.acme.user_id));
    let globex = globex.await.unwrap();
    let projects = acme.amira.open(&of(&globex, "/projects")).await;
    acme.amira
        .submit(&projects, "Create Project", &[("name", "Billing")])
        .await;
    let page = acme
        .amira
        .open(&of(&globex, "/projects/3/notifications"))
        .await;
    let fields = [
        ("name", "Agency"),
        ("to", "address"),
        ("email", "alerts@example.net"),
    ];
    let added = acme.amira.submit(&page, "Add email Channel", &fields).await;
    added.shows("The address was asked to confirm.");
    assert!(
        row(&added, "Agency")
            .html
            .contains("Waiting for confirmation.")
    );
    let asked = acme.mail.next().await;
    assert_eq!(asked.subject, "Confirm Notifications from Warder");
    // Its page names the Organisation that asks.
    let page = reader.open(&links(&acme.server, &asked)[0]).await;
    page.shows_heading("Get Notifications from Globex?");
}

#[tokio::test]
async fn the_reader_stops_every_email_without_signing_in_and_the_owners_are_told_once_it_had_confirmed()
 {
    let mut acme = Acme::start().await;
    // Stopped from the request: the Owners are not told, as nothing was sent.
    let request = acme.ask("Ops", "ops@example.org").await;
    let mut reader = Browser::new(&acme.server);
    let stop = stop_link(&acme.server, &request);
    let page = reader.open(&stop).await;
    let stopped = reader.submit(&page, "Stop emails", &[]).await;
    stopped.shows_heading("Emails stopped");
    stopped.shows_words("Acme & Sons can no longer email ops@example.org, or ask to.");
    let ops = acme.row("Ops").await;
    assert!(ops.html.contains("Stopped by its recipient."), "{ops}");
    assert!(
        !ops.html.contains("Ask again") && !ops.html.contains("Send test"),
        "{ops}"
    );
    // Its link to confirm works no more.
    assert_eq!(
        reader.open(&links(&acme.server, &request)[0]).await.status,
        410
    );
    // Nor can the Organisation ask it again.
    let typed = [("to", "address"), ("email", "ops@example.org")];
    let refused = acme.add_email("Ops too", &typed).await;
    assert_eq!(refused.status, 422);
    assert!(
        refused
            .html
            .contains("This address stopped every email of this Organisation."),
        "{}",
        refused.html
    );
    let page = reader.open(&stop).await;
    page.shows_heading("You stopped these emails");
    let allowed = reader.submit(&page, "Allow them again", &[]).await;
    allowed.shows_heading("Emails allowed again");
    assert!(acme.until_idle_and_empty().await);

    // Stopped from a Notification, after it had confirmed.
    acme.add_rule(1, &[1]).await;
    let sdk = acme.sdk.clone();
    acme.notify(&sdk, 1, "Card declined", 1).await;
    let notified = acme.mail.next().await;
    assert_eq!(stop_link(&acme.server, &notified), stop);
    let page = reader.open(&stop).await;
    reader.submit(&page, "Stop emails", &[]).await;
    let told = acme.mail.next().await;
    assert_eq!(told.recipient, "amira@example.com");
    assert_eq!(
        told.subject,
        "ops@example.org stopped the Notifications of Acme & Sons"
    );
    assert!(told.text.contains("Ops of Shop"), "{}", told.text);
    let sent = acme.sent;
    acme.sent = sent + 1;
    let event = json!({ "message": "Card stolen", "fingerprint": ["Card stolen"] });
    sdk.capture(&event_id(acme.sent), &event).await;
    open_until_it_shows(
        &mut acme.amira,
        &of(&acme.acme, "/projects/1/issues"),
        "Card stolen",
    )
    .await;
    assert!(acme.until_idle_and_empty().await);
    let ops = acme.row("Ops").await;
    assert!(ops.html.contains("Stopped by its recipient."), "{ops}");
}

impl Acme {
    /// Whether no email was sent once the server sleeps for nothing.
    async fn until_idle_and_empty(&self) -> bool {
        self.until_idle().await;
        self.mail.is_empty()
    }
}

#[tokio::test]
async fn requests_count_as_invitations_and_an_address_is_asked_once_a_day_and_three_times_in_all() {
    let mut acme = Acme::start().await;
    let limits = Limits {
        invitations_a_day: Some(2),
        ..Limits::default()
    };
    acme.extension.limit(LimitsRule::Are(limits));
    acme.ask("Agency", "alerts@example.net").await;
    let members = acme.amira.open(&of(&acme.acme, "/members")).await;
    let fields = [("email", "hana@example.com"), ("role", "viewer")];
    acme.amira
        .submit(&members, "Send Invitation", &fields)
        .await
        .shows("Invitation emailed to");
    acme.mail.next().await;
    let typed = [("to", "address"), ("email", "desk@example.net")];
    let refused = acme.add_email("Desk", &typed).await;
    assert_eq!(refused.status, 422);
    let over = "This Organisation may make 2 Invitations in 24 hours, and asking an address to confirm counts as one.";
    assert!(refused.html.contains(over), "{}", refused.html);

    for (asked, next) in [(2, "3 Jan 2030"), (3, "")] {
        let agency = acme.row("Agency").await;
        assert!(agency.is_disabled("Ask again"), "{agency}");
        acme.server.clock.advance(DAY);
        let page = acme.amira.open(&acme.channels(1)).await;
        let again = acme
            .amira
            .submit(&page, "Ask again for alerts@example.net", &[])
            .await;
        again.shows("The address was asked to confirm.");
        let request = acme.mail.next().await;
        assert_eq!(request.recipient, "alerts@example.net");
        let agency = row(&again, "Agency");
        match asked {
            3 => assert!(agency.html.contains("It was asked 3 times"), "{agency}"),
            _ => assert!(
                agency
                    .html
                    .contains(&format!("It can be asked again {next}")),
                "{agency}"
            ),
        }
    }
    acme.server.clock.advance(DAY);
    let agency = acme.row("Agency").await;
    assert!(!agency.html.contains("Ask again"), "{agency}");
    // Its reader can still confirm with a link that works.
    assert!(agency.html.contains("the link works until"), "{agency}");
}

#[tokio::test]
async fn the_extensions_limit_of_recipients_is_asked_when_one_is_added_and_counts_each_once() {
    let mut acme = Acme::start().await;
    let limits = Limits {
        email_recipients: Some(2),
        ..Limits::default()
    };
    acme.extension.limit(LimitsRule::Are(limits));
    acme.add_email("Amira", &[("to", "member")])
        .await
        .shows("The Channel was added.");
    acme.ask("Agency", "alerts@example.net").await;
    // Once, however many Channels send to it.
    let typed = [("to", "address"), ("email", "alerts@example.net")];
    acme.add_email("Agency too", &typed)
        .await
        .shows("The Channel was added.");
    let typed = [("to", "address"), ("email", "desk@example.net")];
    let refused = acme.add_email("Desk", &typed).await;
    assert_eq!(refused.status, 422);
    let over = "Acme &#38; Sons may email 2 recipients, and its Channels do.";
    assert!(refused.html.contains(over), "{}", refused.html);
    let added = acme.add_email("Amira too", &[("to", "member")]).await;
    added.shows("The Channel was added.");

    // Lowering it removes nobody.
    let limits = Limits {
        email_recipients: Some(1),
        ..Limits::default()
    };
    acme.extension.limit(LimitsRule::Are(limits));
    let page = acme.amira.open(&acme.channels(1)).await;
    let saved = acme
        .amira
        .submit(&page, "Save Channel Agency", &[("name", "Agency")])
        .await;
    saved.shows("The Channel was saved.");

    acme.extension.limit(LimitsRule::Unreadable);
    let typed = [("to", "address"), ("email", "desk@example.net")];
    let refused = acme.add_email("Desk", &typed).await;
    assert_eq!(refused.status, 422);
    let again = "The limits of this Organisation could not be read. Try again in a minute.";
    assert!(refused.html.contains(again), "{}", refused.html);
    assert!(acme.until_idle_and_empty().await);
}

#[tokio::test]
async fn the_hourly_limit_before_a_digest_counts_for_the_recipient_across_the_projects() {
    let mut acme = Acme::start().await;
    let projects = acme.amira.open(&of(&acme.acme, "/projects")).await;
    let till = acme
        .amira
        .submit(&projects, "Create Project", &[("name", "Till")])
        .await;
    let till = Sdk::new(&till);
    acme.add_email_to(1, "Amira", &[("to", "member")])
        .await
        .shows("The Channel was added.");
    acme.add_email_to(2, "Amira", &[("to", "member")])
        .await
        .shows("The Channel was added.");
    acme.add_rule(1, &[1]).await;
    acme.add_rule(2, &[2]).await;
    let shop = acme.sdk.clone();
    for (sdk, project, title) in [(&shop, 1, "One"), (&till, 2, "Two"), (&shop, 1, "Three")] {
        acme.notify(sdk, project, title, 1).await;
        let email = acme.mail.next().await;
        assert!(email.subject.ends_with(title), "{}", email.subject);
    }
    // The fourth in the hour waits for its end, in another Project too.
    acme.sent += 1;
    let event = json!({ "message": "Four", "fingerprint": ["Four"] });
    till.capture(&event_id(acme.sent), &event).await;
    let page = acme.channels(2);
    let waits = "1 Notification with 1 Issue waits. The next is due 1 Jan 2030, 01:00 UTC.";
    open_until_it_shows(&mut acme.amira, &page, waits).await;
    acme.server.clock.advance(HOUR);
    let digest = acme.mail.next().await;
    assert!(
        digest.subject.starts_with("Digest of 1 Issue"),
        "{}",
        digest.subject
    );
}

#[tokio::test]
async fn the_confirmation_of_a_members_address_ends_with_their_membership() {
    let mut acme = Acme::start().await;
    let request = acme.ask("Hana", "hana@example.com").await;
    let mut hana = Browser::new(&acme.server);
    let page = hana.open(&links(&acme.server, &request)[0]).await;
    hana.submit(&page, "Yes, send them", &[])
        .await
        .shows("You’re confirmed");
    assert!(!acme.row("Hana").await.html.contains("Waiting"));
    let members = acme.amira.open(&of(&acme.acme, "/members")).await;
    let fields = [("email", "hana@example.com"), ("role", "viewer")];
    acme.amira
        .submit(&members, "Send Invitation", &fields)
        .await;
    let invitation = acme.mail.next().await;
    let link = links(&acme.server, &invitation).remove(0);
    accept(&acme.server, &link, "Hana Ito").await;
    assert!(!acme.row("Hana").await.html.contains("Waiting"));

    let members = acme.amira.open(&of(&acme.acme, "/members")).await;
    let removed = acme
        .amira
        .submit(&row_of(&members, "hana@example.com"), "Remove Member", &[])
        .await;
    removed.shows("The Member was removed.");
    let hana = acme.row("Hana").await;
    assert!(hana.html.contains("Waiting for confirmation."), "{hana}");
    // It was asked today.
    assert!(
        hana.html.contains("It can be asked again 2 Jan 2030"),
        "{hana}"
    );
    assert!(hana.is_disabled("Ask again"), "{hana}");
    acme.server.clock.advance(DAY);
    assert!(!acme.row("Hana").await.is_disabled("Ask again"));
}

#[tokio::test]
async fn a_channel_with_its_own_smtp_server_sends_to_any_address_at_once() {
    let mut acme = Acme::start().await;
    let mut own = own_mail_server(&acme.internet);
    let typed = [
        ("to", "address"),
        ("email", "oncall@example.com"),
        ("smtp", OWN_SMTP),
    ];
    let added = acme.add_email("Own", &typed).await;
    added.shows("The Channel was added.");
    assert!(!row(&added, "Own").html.contains("Waiting"));
    acme.add_rule(1, &[1]).await;
    let sdk = acme.sdk.clone();
    acme.notify(&sdk, 1, "Card declined", 1).await;
    let email = own.next().await;
    assert_eq!(email.recipient, "oncall@example.com");
    assert!(!email.text.contains("/emails/"), "{}", email.text);
    assert!(acme.until_idle_and_empty().await);
}

#[tokio::test]
async fn with_one_organisation_another_address_gets_emails_at_once_and_links_end() {
    let mut mail = MailServer::start();
    let mut team = crate::alerting::Team::start_with(Some(&mail)).await;
    let typed = [("to", "address"), ("email", "oncall@example.com")];
    team.add_email("Mailbox", &typed)
        .await
        .shows("The Channel was added.");
    team.add_rule("Everything", &[("channel-2", "on")]).await;
    team.email_about("Card declined").await;
    let email = mail.next().await;
    assert_eq!(email.recipient, "oncall@example.com");
    assert!(!email.text.contains("/emails/"), "{}", email.text);

    // There are no such links, and what looks like one leads nowhere.
    let mut visitor = Browser::new(&team.server);
    for link in [
        format!("/emails/confirm/{}", "a".repeat(64)),
        format!("/emails/stop/{}", "a".repeat(80)),
        "/emails/stop/none".to_owned(),
    ] {
        let page = visitor.open(&link).await;
        assert_eq!(page.status, 410, "{link}");
        assert!(page.html.contains("This link no longer works"));
    }
}

#[tokio::test]
async fn a_link_to_confirm_works_for_seven_days() {
    let mut acme = Acme::start().await;
    let request = acme.ask("Agency", "alerts@example.net").await;
    let confirm = links(&acme.server, &request).remove(0);
    let mut reader = Browser::new(&acme.server);
    let page = reader.open(&confirm).await;
    acme.server
        .clock
        .advance(Duration::from_secs(7 * 24 * 60 * 60));
    let ended = reader.submit(&page, "Yes, send them", &[]).await;
    assert_eq!(ended.status, 410);
    // Amira's session ended too.
    acme.amira = sign_in(&acme.server, "amira@example.com").await.0;
    let agency = acme.row("Agency").await;
    assert!(
        agency.html.contains("and the link no longer works."),
        "{agency}"
    );
}
