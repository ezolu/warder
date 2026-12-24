//! A Closed Organisation, which an Extension closes and opens again (ADR 0018): it takes no data, sends nothing, and its
//! pages are shut, while its data is kept.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use rusqlite::Connection;
use serde_json::json;
use warder::extension::{ClosedOrganisation, Created, Item, Message, Places, To};

use crate::{
    alerting::{MINUTE, PAGE, Team, issues},
    apart::{FilledAcme, OUTSIDE, create_acme_and_globex, filled_acme, of, sdk_in},
    expiring::until_no_payloads,
    roles::route_of,
    support::{
        browser::{Browser, Page},
        extension::{PlacesRule, TestExtension},
        jobs::Job,
        mail::MailServer,
        people::{PASSWORD, accept, set_up, sign_in},
        sdk::{
            Answer, KeyIn, Sdk, answer, check_in_envelope, create_project, envelope, event_id, log,
            logs_envelope, open_until_issue_events, open_until_it_shows,
        },
        server::TestServer,
        shop::state,
        soon,
    },
};

const EVERY_CATEGORY: &str = "3600:error;default;log_item;log_byte;monitor;transaction;span;\
    replay;profile;profile_chunk;profile_chunk_ui;metric_bucket;metric;trace_metric;session;\
    attachment;feedback";

/// Checks that everything was refused for an hour, for the reason `reason` with the scope `scope`.
#[track_caller]
fn is_refused_for_an_hour(answer: &Answer, scope: &str, reason: &str) {
    assert_eq!(answer.status, 429, "{answer:?}");
    let limits = answer.header("x-sentry-rate-limits").unwrap();
    let expected = format!("{EVERY_CATEGORY}:{scope}:{reason},");
    assert!(limits.starts_with(&expected), "{limits}");
    assert_eq!(answer.header("retry-after"), Some("3600"));
    assert!(!answer.body.contains("\"id\""), "{answer:?}");
}

/// A server that holds many Organisations, built with `extension`: Acme, whose Owner is Amira, and Globex, whose Owner is
/// Bo.
async fn acme_and_globex(extension: &Arc<TestExtension>) -> (TestServer, Created, Created) {
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (acme, globex) = create_acme_and_globex(extension).await;
    (server, acme, globex)
}

#[tokio::test]
async fn a_closed_organisation_refuses_all_its_ingest_and_takes_it_again_with_the_same_dsns_once_open()
 {
    let extension = TestExtension::of_many();
    let (server, acme, globex) = acme_and_globex(&extension).await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let shop = sdk_in(&mut amira, &acme, "Storefront").await;
    let archived = sdk_in(&mut amira, &acme, "Archived").await;
    let page = amira.open(&of(&acme, "/projects/2/settings")).await;
    amira.submit(&page, "Archive Project", &[]).await;
    let deleted = sdk_in(&mut amira, &acme, "Deleted").await;
    let page = amira.open(&of(&acme, "/projects/3/settings")).await;
    let fields = [("name", "Deleted"), ("password", PASSWORD)];
    amira.submit(&page, "Delete Project", &fields).await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let other = sdk_in(&mut bo, &globex, "Billing").await;

    let core = extension.core();
    assert!(core.close_organisation(acme.organisation_id).await.unwrap());
    // Closing it again changes nothing.
    assert!(!core.close_organisation(acme.organisation_id).await.unwrap());

    const CLOSED: (&str, &str) = ("organization", "organization_closed");
    let event = envelope(&event_id(1), &json!({ "message": "It broke" }));
    for sdk in [&shop, &archived, &deleted] {
        for key_in in [KeyIn::Header, KeyIn::Query, KeyIn::Envelope] {
            let answered = sdk.send_with(key_in, &event).await;
            is_refused_for_an_hour(&answered, CLOSED.0, CLOSED.1);
        }
    }
    let logs = logs_envelope(&[log(0.0, "Paid")]);
    is_refused_for_an_hour(&shop.send(logs).await, CLOSED.0, CLOSED.1);
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    let answered = shop.send(check_in_envelope(&check_in)).await;
    is_refused_for_an_hour(&answered, CLOSED.0, CLOSED.1);
    let store = format!(
        "{}?sentry_key={}",
        shop.store_address(),
        shop.dsn.username()
    );
    let store = reqwest::Client::new()
        .post(store)
        .body("{\"message\":\"It broke\"}");
    is_refused_for_an_hour(&answer(store).await, CLOSED.0, CLOSED.1);
    for method in [reqwest::Method::GET, reqwest::Method::POST] {
        let address = shop.check_in_address("backup", "?status=ok");
        let request = reqwest::Client::new().request(method, address);
        is_refused_for_an_hour(&answer(request).await, CLOSED.0, CLOSED.1);
    }
    // The other Organisation is not refused.
    other
        .capture(&event_id(2), &json!({ "message": "It broke at Globex" }))
        .await;
    open_until_it_shows(&mut bo, &of(&globex, "/issues"), "It broke at Globex").await;

    // It stays closed after a restart.
    let server = server.stop().await.start().await;
    let shop = shop.on(&server);
    is_refused_for_an_hour(&shop.send(&event).await, CLOSED.0, CLOSED.1);

    let core = extension.core();
    assert!(core.open_organisation(acme.organisation_id).await.unwrap());
    assert!(!core.open_organisation(acme.organisation_id).await.unwrap());
    // The same DSNs work, and what was archived or pending deletion still is.
    shop.capture(&event_id(3), &json!({ "message": "It broke again" }))
        .await;
    let mut amira = amira.on(&server);
    let issues = of(&acme, "/projects/1/issues");
    open_until_it_shows(&mut amira, &issues, "It broke again").await;
    let archived = archived.on(&server);
    let answered = archived.send(&event).await;
    is_refused_for_an_hour(&answered, "project", "project_archived");
    let deleted = deleted.on(&server);
    let answered = deleted.send(&event).await;
    is_refused_for_an_hour(&answered, "project", "project_pending_deletion");
    server.clock.advance(Duration::from_secs(10));
    let refused = "5 Events while the Organisation was closed, 3 Check-ins while the Organisation was closed, \
        1 Log while the Organisation was closed.";
    open_until_it_shows(&mut amira, &issues, refused).await;
}

/// What only Acme's pages have, which none may show while it is closed.
const ACME_ONLY: [&str; 6] = [
    "Storefront",
    "It broke at Acme",
    "The card of Acme was declined",
    "acme-backup",
    "Acme on call",
    "acme-cards",
];

/// Has Amira invite `email` to Acme with `role`, and returns the browser of `name`, who accepts.
async fn join_acme(filled: &mut FilledAcme, (name, email): (&str, &str), role: &str) -> Browser {
    let members = filled.amira.open(&of(&filled.acme, "/members")).await;
    let fields = [("email", email), ("role", role)];
    let invited = filled
        .amira
        .submit(&members, "Send Invitation", &fields)
        .await;
    invited.shows("Invitation emailed to");
    // Others may wait before it, such as those about the Project that was deleted.
    let link = loop {
        let sent = filled.mail.next().await;
        if sent.recipient == email {
            break sent.link();
        }
    };
    let link = link.strip_prefix(filled.server.origin()).unwrap();
    let (browser, page) = accept(&filled.server, link, name).await;
    assert_eq!(page.status, 200, "{}", page.html);
    browser
}

/// Checks that `page` says only that Acme is closed, with `text` and its link to the plans if there is any.
#[track_caller]
fn is_closed(page: &Page, acme: &str, text: Option<&str>, about: &str) {
    assert_eq!(page.status, 404, "{about}: {}", page.html);
    assert_eq!(
        page.heading().as_deref(),
        Some("Acme is closed"),
        "{about}: {}",
        page.html
    );
    let explained = "Its pages are shut, and it takes no data until it is opened again.";
    assert!(page.html.contains(explained), "{about}: {}", page.html);
    match text {
        Some(text) => {
            assert!(page.says(&format!("{text} Plans")), "{about}: {page}");
            assert_eq!(page.link("Plans").as_deref(), Some("/plans"), "{about}");
        }
        None => assert!(!page.html.contains("Pay to open"), "{about}: {}", page.html),
    }
    for only in ACME_ONLY {
        assert!(!page.html.contains(only), "{only}, {about}: {}", page.html);
    }
    for tag in page.tags() {
        let leads_to = match tag.name.as_str() {
            "a" => tag.attributes.get("href"),
            "form" => tag.attributes.get("action"),
            _ => continue,
        };
        if let Some(leads_to) = leads_to {
            assert!(!leads_to.starts_with(acme), "{leads_to}, {about}");
        }
    }
}

#[tokio::test]
async fn every_page_of_a_closed_organisation_says_only_that_to_every_role_and_all_is_there_once_open()
 {
    let mut filled = filled_acme().await;
    let mut admin = join_acme(&mut filled, ("Ada Admin", "ada@example.com"), "admin").await;
    let mut contributor = join_acme(
        &mut filled,
        ("Cole Contributor", "cole@example.com"),
        "contributor",
    )
    .await;
    let FilledAcme {
        server,
        extension,
        acme,
        globex,
        mut amira,
        mut cai,
        mut bo,
        pages,
        forms,
        ..
    } = filled;
    let acme_path = of(&acme, "");
    let mut before = BTreeMap::new();
    for address in pages.keys() {
        before.insert(address.clone(), amira.open(address).await.html);
    }
    let streams: Vec<String> = pages.values().filter_map(Page::live).collect();
    let stream = pages.values().find(|page| page.live().is_some()).unwrap();
    let mut live = amira.watch(stream).await;

    let text = ClosedOrganisation {
        text: "Pay to open <b>Acme</b> again.".to_owned(),
        link: Some(Item::new("Plans", To::OfInstallation("/plans".to_owned()))),
    };
    let places = Places {
        closed_organisation: Some(text),
        ..Places::default()
    };
    extension.fill(PlacesRule::AreNow(places));
    assert!(
        extension
            .core()
            .close_organisation(acme.organisation_id)
            .await
            .unwrap()
    );
    // What was open ends, after what it had sent.
    while live.next_event().await.is_some() {}

    let escaped = Some("Pay to open <b>Acme</b> again.");
    let routes = server.routes();
    let mut tried = BTreeSet::new();
    let mut people = [
        ("Owner", &mut amira),
        ("Admin", &mut admin),
        ("Contributor", &mut contributor),
        ("Viewer", &mut cai),
    ];
    for address in pages.keys() {
        let path = address.strip_prefix(&acme_path).unwrap();
        tried.insert(route_of(routes, "GET", path).to_owned());
        for (role, browser) in &mut people {
            let page = browser.open(address).await;
            is_closed(&page, &acme_path, escaped, &format!("{role} on {address}"));
        }
    }
    for address in &streams {
        let path = address.strip_prefix(&acme_path).unwrap();
        tried.insert(route_of(routes, "GET", path).to_owned());
        for (role, browser) in &mut people {
            let answer = browser.request_live(address).await;
            assert_eq!(answer.status(), 404, "{role} on {address}");
        }
    }
    for form in &forms {
        let path = form.action.strip_prefix(&acme_path).unwrap();
        tried.insert(route_of(routes, "POST", path).to_owned());
        for (role, browser) in &mut people {
            let own = browser.open("/account").await;
            assert_eq!(own.status, 200, "{role}");
            let token = own.field("form_token").attributes["value"].clone();
            let mut fields = form.fields.clone();
            fields.insert("form_token".to_owned(), token);
            let sent = browser.post(&form.action, &fields).await;
            is_closed(
                &sent,
                &acme_path,
                escaped,
                &format!("{role} after {form:?}"),
            );
        }
    }
    let untried: Vec<_> = routes.iter().filter(|it| !tried.contains(*it)).collect();
    let unknown: Vec<_> = untried
        .iter()
        .filter(|it| !OUTSIDE.contains(&it.as_str()))
        .collect();
    assert!(unknown.is_empty(), "try {unknown:?}, or name it in OUTSIDE");

    // If the Extension fails, the page says only that it is closed.
    extension.fill(PlacesRule::Unreadable);
    let page = amira.open(&of(&acme, "/")).await;
    is_closed(&page, &acme_path, None, "with a failing Extension");
    // The rest of the installation is open.
    extension.fill(PlacesRule::AreNow(Places::default()));
    amira.open("/account").await.shows("Acme");
    let own = bo.open(&of(&globex, "/")).await;
    own.shows_heading("Dashboard");

    // Once it is open, everything is as it was, but that its Cron Monitors wait for a Check-in.
    assert!(
        extension
            .core()
            .open_organisation(acme.organisation_id)
            .await
            .unwrap()
    );
    for (address, html) in &before {
        let after = amira.open(address).await;
        let path = address.strip_prefix(&acme_path).unwrap();
        if path.starts_with("/projects/1/cron-monitors") && !path.ends_with("/new") {
            after.shows("Waiting for the next Check-in");
        } else {
            assert_eq!(&after.html, html, "{address}");
        }
    }
}

#[tokio::test]
async fn cron_monitors_expect_nothing_while_closed_and_wait_for_a_check_in_once_open() {
    const FIRST: &str = "/projects/1/cron-monitors/1";
    let extension = TestExtension::new();
    let mut job = Job::built_with(extension.clone()).await;
    job.send("error", json!({})).await;
    job.until_recorded().await;
    job.browser
        .open(FIRST)
        .await
        .shows("Next run expected 2 Jan 2030, 00:00 UTC");
    // One that arrived before is recorded after.
    let main = Connection::open(job.server.data_dir().join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON runs
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    job.send("ok", json!({ "environment": "staging" })).await;
    job.until_processing_failed().await;

    assert!(extension.core().close_organisation(1).await.unwrap());
    main.execute_batch("DROP TRIGGER refuse").unwrap();
    job.pass(1);
    let staging = "SELECT count(*) FROM runs JOIN cron_environments ON cron_environments.id = runs.cron_environment_id
        WHERE cron_environments.name = 'staging'";
    let wait = async {
        while main
            .query_row(staging, [], |row| row.get::<_, i64>(0))
            .unwrap()
            == 0
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(wait).await;
    // Had it expected runs, two would be missed.
    job.pass(2 * 24 * 60 * 60);
    assert!(extension.core().open_organisation(1).await.unwrap());

    for address in [FIRST, &format!("{FIRST}?environment=staging")] {
        let page = job.browser.open(address).await;
        page.shows_words("Waiting for the next Check-in.");
        assert!(!page.html.contains("Next run expected"), "{}", page.html);
        assert!(!page.is_marked("Missed"), "{}", page.html);
    }
    // Nobody resolved its Issue.
    let issue = job.browser.open("/projects/1/issues/1").await;
    assert_eq!(state(&issue), "Open");
    job.pass(24 * 60 * 60);
    job.send("ok", json!({})).await;
    let page = job.page().await;
    page.shows("Next run expected 5 Jan 2030, 00:00 UTC");
    assert!(!page.is_marked("Missed"), "{}", page.html);
}

#[tokio::test]
async fn what_waits_is_dropped_and_nothing_about_a_closed_organisation_is_sent_then_or_later() {
    let extension = TestExtension::new();
    let mut team = Team::start_with_extension(extension.clone()).await;
    team.add_rule("Everything", &[]).await;
    team.send("Card declined").await;
    team.send("Noise").await;
    team.until_listed("Noise").await;
    team.press(2, "Mute until then", &[("until", "2030-01-01T00:10")])
        .await;
    team.until_waiting("1 Notification with 2 Issues waits.")
        .await;
    // A test that hangs.
    team.receiver.reply("");
    let page = team.browser.open(PAGE).await;
    let (action, fields) = page.form("Send test");
    let mut browser = team.browser.clone();
    let pressed = tokio::spawn(async move { browser.post(&action, &fields).await });
    team.receiver.next().await;
    team.server.clock.advance(Duration::from_secs(3));
    soon(pressed).await.unwrap();

    let core = extension.core();
    assert!(core.close_organisation(1).await.unwrap());
    team.receiver.reply("HTTP/1.1 204 No Content\r\n\r\n");
    let message = Message {
        title: "Over the quota".to_owned(),
        text: "Choose a plan with more room.".to_owned(),
    };
    let notified = core.write(move |change| change.notify(1, &message)).await;
    assert_eq!(notified.unwrap(), 0);
    // The Mute ends while it is closed, and that is gathered, which no rule tells.
    team.server.clock.advance(10 * MINUTE);
    let main = Connection::open(team.server.data_dir().join("warder.sqlite3")).unwrap();
    let gathered = "SELECT EXISTS (SELECT 1 FROM issue_history WHERE kind = 'mute_ended_by_time')
        AND read_history = (SELECT max(id) FROM issue_history) FROM notifying";
    let wait = async {
        while !main
            .query_row(gathered, [], |row| row.get::<_, bool>(0))
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(wait).await;
    team.server.clock.advance(60 * MINUTE);
    team.until_idle().await;

    assert!(core.open_organisation(1).await.unwrap());
    let page = team.browser.open(PAGE).await;
    page.shows("was interrupted.");
    assert!(
        !page.html.contains("waits. The next is due"),
        "{}",
        page.html
    );
    team.server.clock.advance(60 * MINUTE);
    team.until_idle().await;
    assert!(team.receiver.is_empty());
    team.send("Out of stock").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;
    team.server.clock.advance(MINUTE);
    let notified = team.notified().await;
    let new = ("Out of stock".to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&notified), [new]);
}

/// Has someone ask for a link to set a new password for `email`, which is no email of an Organisation.
async fn ask_for_a_new_password(server: &TestServer, email: &str) {
    let mut visitor = Browser::new(server);
    let forgot = visitor.open("/password").await;
    let asked = visitor
        .submit(&forgot, "Email me a link", &[("email", email)])
        .await;
    asked.shows("Check your email");
}

/// Returns once something waits until `seconds` from now.
async fn until_waiting_for(server: &TestServer, seconds: u64) {
    let until = server.clock.now() + Duration::from_secs(seconds);
    server.until_waiting_for(until).await;
}

#[tokio::test]
async fn no_email_of_a_closed_organisation_is_sent_also_if_it_waited_before() {
    let mut mail = MailServer::start();
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let (acme, _) = create_acme_and_globex(&extension).await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    sdk_in(&mut amira, &acme, "Storefront").await;
    sdk_in(&mut amira, &acme, "Deleted").await;
    // The mail server hangs on an email that is no Organisation's, so that the others wait behind it.
    mail.hang("CONNECT");
    ask_for_a_new_password(&server, "bo@example.com").await;
    until_waiting_for(&server, 10).await;

    // An Invitation, whose page waits for it for 3 seconds.
    let members = amira.open(&of(&acme, "/members")).await;
    let mut inviter = amira.clone();
    let inviting = tokio::spawn(async move {
        let fields = [("email", "hana@example.com"), ("role", "viewer")];
        inviter.submit(&members, "Send Invitation", &fields).await
    });
    until_waiting_for(&server, 3).await;
    server.clock.advance(Duration::from_secs(3));
    let invited = soon(inviting).await.unwrap();
    invited.shows("still being sent");
    // A request to confirm an address.
    let page = amira.open(&of(&acme, "/projects/1/notifications")).await;
    let fields = [
        ("name", "Acme agency"),
        ("to", "address"),
        ("email", "alerts@example.net"),
    ];
    let asked = amira.submit(&page, "Add email Channel", &fields).await;
    asked.shows("The address was asked to confirm.");
    // An email to the Owners about a deleted Project.
    let page = amira.open(&of(&acme, "/projects/2/settings")).await;
    let fields = [("name", "Deleted"), ("password", PASSWORD)];
    let deleted = amira.submit(&page, "Delete Project", &fields).await;
    assert_eq!(deleted.status, 200, "{}", deleted.html);

    assert!(
        extension
            .core()
            .close_organisation(acme.organisation_id)
            .await
            .unwrap()
    );
    mail.recover();
    server.clock.advance(Duration::from_secs(7));
    ask_for_a_new_password(&server, "amira@example.com").await;
    let sent = mail.next().await;
    assert_eq!(sent.recipient, "amira@example.com");
    assert!(sent.subject.contains("password"), "{}", sent.subject);
    assert!(mail.is_empty());

    // Once it is open, nothing of that is sent late, and the Invitation was not sent.
    assert!(
        extension
            .core()
            .open_organisation(acme.organisation_id)
            .await
            .unwrap()
    );
    let members = amira.open(&of(&acme, "/members")).await;
    let hana = members.row("hana@example.com").unwrap();
    assert_eq!(hana.marks(), ["Viewer", "Not sent"]);
    ask_for_a_new_password(&server, "bo@example.com").await;
    assert_eq!(mail.next().await.recipient, "bo@example.com");
    assert!(mail.is_empty());
}

#[tokio::test]
async fn with_one_organisation_its_pages_close_and_its_data_expires_by_age_meanwhile() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut amira, "Shop").await);
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    let issue = "/projects/1/issues/1";
    open_until_issue_events(&mut amira, issue, "1 Event").await;

    assert!(extension.core().close_organisation(1).await.unwrap());
    for address in ["/", issue, "/members", "/organisation/settings"] {
        let page = amira.open(address).await;
        assert_eq!(page.status, 404, "{address}: {}", page.html);
        let closed = Some("Acme & Sons is closed");
        assert_eq!(
            page.heading().as_deref(),
            closed,
            "{address}: {}",
            page.html
        );
        assert!(!page.html.contains("It broke"), "{address}");
    }
    // What is the User's own, or the Operator's, is not the Organisation's.
    for address in ["/account", "/organisation/self-health"] {
        assert_eq!(amira.open(address).await.status, 200, "{address}");
    }
    server.clock.advance(Duration::from_secs(91 * 24 * 60 * 60));
    until_no_payloads(server.data_dir()).await;

    assert!(extension.core().open_organisation(1).await.unwrap());
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let page = amira.open(issue).await;
    page.shows_heading("It broke");
    page.shows("Its Events have expired.");
}

/// An error on purpose, which has [`warder::extension::Core::write`] roll back what was done.
#[derive(Debug)]
struct OnPurpose;

impl From<warder::storage::Error> for OnPurpose {
    fn from(error: warder::storage::Error) -> Self {
        panic!("the database failed: {error}")
    }
}

/// The notes that the Extension kept.
async fn notes(extension: &TestExtension) -> Vec<String> {
    let read = |reading: &warder::extension::Reading<'_>| {
        let mut query = reading.prepare("SELECT note FROM test_notes ORDER BY rowid")?;
        let notes = query.query_map([], |row| row.get(0))?;
        Ok::<_, warder::storage::Error>(notes.collect::<Result<Vec<String>, _>>()?)
    };
    extension.core().read(read).await.unwrap()
}

#[tokio::test]
async fn an_extension_closes_and_opens_an_organisation_in_its_own_transaction_with_what_it_keeps_of_why()
 {
    let extension = TestExtension::of_many();
    let (server, acme, _) = acme_and_globex(&extension).await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let shop = sdk_in(&mut amira, &acme, "Storefront").await;
    let id = acme.organisation_id;
    let core = extension.core();

    // Closed in a transaction that rolls back: nothing of it stays.
    let undone = core
        .write(move |change| {
            change.execute(
                "INSERT INTO test_notes (project_id, note) VALUES (1, 'closed: its Owner asked')",
                [],
            )?;
            assert!(change.close_organisation(id)?);
            assert!(change.organisation(id)?.unwrap().is_closed);
            Err::<(), _>(OnPurpose)
        })
        .await;
    assert!(matches!(undone, Err(OnPurpose)), "{undone:?}");
    assert!(notes(&extension).await.is_empty());
    let found = core.read(move |reading| reading.organisation(id)).await;
    assert!(!found.unwrap().unwrap().is_closed);
    shop.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    let issues = of(&acme, "/projects/1/issues");
    open_until_it_shows(&mut amira, &issues, "It broke").await;
    let page = amira.open(&of(&acme, "/projects")).await;
    assert_eq!(page.status, 200, "{}", page.html);

    // Closed in one that commits, with the note: wholly closed.
    let closed = core
        .write(move |change| {
            change.execute(
                "INSERT INTO test_notes (project_id, note) VALUES (1, 'closed: its Owner asked')",
                [],
            )?;
            let closed = change.close_organisation(id)?;
            // Closing it again in the same transaction changes nothing.
            assert!(!change.close_organisation(id)?);
            Ok::<_, warder::storage::Error>(closed)
        })
        .await;
    assert!(closed.unwrap());
    assert_eq!(notes(&extension).await, ["closed: its Owner asked"]);
    const CLOSED: (&str, &str) = ("organization", "organization_closed");
    let event = envelope(&event_id(2), &json!({ "message": "It broke again" }));
    is_refused_for_an_hour(&shop.send(&event).await, CLOSED.0, CLOSED.1);
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    let answered = shop.send(check_in_envelope(&check_in)).await;
    is_refused_for_an_hour(&answered, CLOSED.0, CLOSED.1);
    let message = Message {
        title: "Over the quota".to_owned(),
        text: "Choose a plan with more room.".to_owned(),
    };
    let notified = core.write(move |change| change.notify(1, &message)).await;
    assert_eq!(notified.unwrap(), 0);
    let page = amira.open(&of(&acme, "/projects")).await;
    is_closed(&page, &of(&acme, ""), None, "closed in a transaction");
    assert!(!core.close_organisation(id).await.unwrap());

    // Opened in one that rolls back, it stays closed.
    let undone = core
        .write(move |change| {
            assert!(change.open_organisation(id)?);
            Err::<(), _>(OnPurpose)
        })
        .await;
    assert!(matches!(undone, Err(OnPurpose)), "{undone:?}");
    is_refused_for_an_hour(&shop.send(&event).await, CLOSED.0, CLOSED.1);

    // Opened in one that commits, with the note: the same DSNs take data.
    let opened = core
        .write(move |change| {
            change.execute("DELETE FROM test_notes", [])?;
            let opened = change.open_organisation(id)?;
            assert!(!change.open_organisation(id)?);
            Ok::<_, warder::storage::Error>(opened)
        })
        .await;
    assert!(opened.unwrap());
    assert!(notes(&extension).await.is_empty());
    shop.capture(&event_id(3), &json!({ "message": "It broke once open" }))
        .await;
    open_until_it_shows(&mut amira, &issues, "It broke once open").await;
    assert!(!core.open_organisation(id).await.unwrap());
}
