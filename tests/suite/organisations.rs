//! An installation that holds many Organisations, each in the address of its pages, as a binary built on the core can
//! have it (ADRs 0017 and 0019).

use std::time::Duration;

use serde_json::json;
use warder::{
    extension::{Created, Message, Owner, organisation_name},
    storage::Error,
};

use crate::support::{
    authenticator::set_up_2fa,
    browser::Browser,
    extension::TestExtension,
    get,
    mail::{Email, MailServer},
    people::{PASSWORD, sign_in},
    sdk::{Sdk, event_id, open_until_it_shows},
    server::TestServer,
    soon,
};

/// A new User as the first Owner of an Organisation.
pub fn new_owner(name: &str, email: &str) -> Owner {
    Owner::New {
        name: name.to_owned(),
        email: email.to_owned(),
        password: PASSWORD.to_owned(),
    }
}

/// A server that holds many Organisations, with two: Acme, whose Owner is Amira, and Globex, whose Owner is Bo.
async fn two_organisations() -> (TestServer, Created, Created) {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let owner = new_owner("Bo Lind", "bo@example.com");
    let globex = core.create_organisation("Globex", owner).await.unwrap();
    (server, acme, globex)
}

#[tokio::test]
async fn an_extension_checks_the_name_of_an_organisation_by_the_rule_that_creating_one_follows() {
    let extension = TestExtension::of_many();
    let _server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();

    let refused = [
        (
            "",
            "the name of the Organisation cannot be used: Enter a name.",
        ),
        (
            "   ",
            "the name of the Organisation cannot be used: Enter a name.",
        ),
        (
            &"x".repeat(101),
            "the name of the Organisation cannot be used: Use at most 100 characters.",
        ),
        (
            "Acme\nSons",
            "the name of the Organisation cannot be used: Use only ordinary characters.",
        ),
    ];
    for (name, problem) in refused {
        let checked = organisation_name(name).unwrap_err();
        assert_eq!(checked.to_string(), problem, "{name:?}");
        let created = core
            .create_organisation(name, Owner::User(acme.user_id))
            .await;
        assert_eq!(created.unwrap_err().to_string(), problem, "{name:?}");
    }

    // A name that another Organisation has is no problem, and it is stored as checked.
    let names = [("  Acme  ", "Acme"), (&"é".repeat(100), &"é".repeat(100))];
    for (name, stored) in names {
        assert_eq!(organisation_name(name).unwrap(), stored);
        let created = core
            .create_organisation(name, Owner::User(acme.user_id))
            .await
            .unwrap();
        let id = created.organisation_id;
        let found = core
            .read(move |reading| Ok::<_, Error>(reading.organisation(id)?.unwrap().name))
            .await
            .unwrap();
        assert_eq!(found, stored);
    }
}

#[tokio::test]
async fn each_organisation_is_in_the_address_of_its_pages() {
    let (server, acme, globex) = two_organisations().await;
    for created in [&acme, &globex] {
        let id = &created.public_id;
        assert!(
            id.len() <= 12 && id.bytes().all(|it| it.is_ascii_alphanumeric()),
            "{id}"
        );
    }
    assert_ne!(acme.public_id, globex.public_id);

    let (mut amira, dashboard) = sign_in(&server, "amira@example.com").await;
    let acme_path = format!("/o/{}", acme.public_id);
    assert_eq!(dashboard.address, format!("{acme_path}/"));
    dashboard.shows("<h1>Dashboard</h1>");
    dashboard.shows("Acme");
    let projects = amira.open(&format!("{acme_path}/projects")).await;
    assert_eq!(projects.status, 200);
    let created = amira
        .submit(&projects, "Create Project", &[("name", "Checkout")])
        .await;
    assert!(
        created
            .address
            .starts_with(&format!("{acme_path}/projects/")),
        "{}",
        created.address
    );

    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let not_found = bo.open("/o/nothing/").await;
    assert_eq!(not_found.status, 404);
    // Only the address to come back to differs.
    let not_found = not_found.html.replace("\"/o/nothing/\"", "\"\"");
    let globex_path = format!("/o/{}", globex.public_id);
    for address in [
        format!("{acme_path}/"),
        format!("{acme_path}/projects/1/issues"),
        "/projects".to_owned(),
        "/projects/1/issues".to_owned(),
        format!("{acme_path}/sign-in"),
    ] {
        let page = bo.open(&address).await;
        let html = page.html.replace(&format!("\"{address}\""), "\"\"");
        assert_eq!((page.status, html), (404, not_found.clone()), "{address}");
    }
    // In Bo's own Organisation, a Project of another is as one that does not exist.
    let none = bo.open(&format!("{globex_path}/projects/99/issues")).await;
    let none = none.html.replace("/projects/99/", "/projects/1/");
    let acmes = bo.open(&format!("{globex_path}/projects/1/issues")).await;
    assert_eq!((acmes.status, acmes.html), (404, none));
    // An address outside any Organisation has none in front.
    assert_eq!(bo.open(&format!("{globex_path}/sign-in")).await.status, 404);
}

#[tokio::test]
async fn an_extension_that_sends_a_user_without_an_organisation_out_of_warder_does_not_start() {
    let stopped = TestServer::start().await.stop().await;
    let elsewhere = TestExtension::of_many_sending_to("https://example.com/start");
    let refused = stopped.refused_with(elsewhere).await.to_string();
    assert!(
        refused.contains("which is no address within Warder"),
        "{refused}"
    );
}

#[tokio::test]
async fn first_run_setup_is_off() {
    let (server, _, _) = two_organisations().await;
    let mut browser = Browser::new(&server);
    let sign_in = browser.open("/").await;
    assert_eq!(sign_in.address, "/sign-in");
    assert_eq!(browser.open("/setup").await.status, 404);
}

#[tokio::test]
async fn the_start_opens_the_organisation_that_the_browser_opened_last_or_else_the_first_joined() {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let globex = core.create_organisation("Globex", Owner::User(acme.user_id));
    let globex = globex.await.unwrap();
    let owner = new_owner("Bo Lind", "bo@example.com");
    let initech = core.create_organisation("Initech", owner).await.unwrap();

    let (mut amira, first) = sign_in(&server, "amira@example.com").await;
    assert_eq!(first.address, format!("/o/{}/", acme.public_id));
    let other = format!("/o/{}/projects", globex.public_id);
    amira.open(&other).await.shows("Globex");
    let last = amira.open("/?range=7d").await;
    assert_eq!(last.address, format!("/o/{}/?range=7d", globex.public_id));
    last.shows("Globex");
    // In another browser, it is the first again.
    let (_, elsewhere) = sign_in(&server, "amira@example.com").await;
    assert_eq!(elsewhere.address, format!("/o/{}/", acme.public_id));
    // Nor does a browser that last opened an Organisation that she is not in open that.
    let initech = initech.public_id;
    amira
        .cookies
        .insert("warder_organisation".to_owned(), initech);
    let start = amira.open("/").await;
    assert_eq!(start.address, format!("/o/{}/", acme.public_id));
}

#[tokio::test]
async fn the_operator_area_is_apart_and_shows_projects_by_id() {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let owner = new_owner("Bo Lind", "bo@example.com");
    let globex = core.create_organisation("Globex", owner).await.unwrap();
    // Only Amira runs the installation.
    let operator = acme.organisation_id;
    extension.name_operators(move |member| member.organisation_id == operator);
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let acme_path = format!("/o/{}", acme.public_id);
    let projects = amira.open(&format!("{acme_path}/projects")).await;
    let fields = [("name", "Checkout")];
    let project = amira.submit(&projects, "Create Project", &fields).await;
    let envelope = format!(
        "{{}}\n{{\"type\":\"event\"}}\n{}",
        "a".repeat(1024 * 1024 + 1)
    );
    assert_eq!(Sdk::new(&project).send(envelope).await.status, 413);
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(10));

    // In the Organisation, its settings are the Owners' alone.
    let settings = amira
        .open(&format!("{acme_path}/organisation/settings"))
        .await;
    settings.shows("Two-factor sign-in");
    assert!(!settings.html.contains("Retention periods"));
    let (_, tabs) = settings.html.split_once("<nav class=\"tabs\"").unwrap();
    let (tabs, _) = tabs.split_once("</nav>").unwrap();
    assert!(!tabs.contains("Self-health"), "{tabs}");
    let operator_area = settings.link_in_rail("Operator area").unwrap();
    assert_eq!(operator_area, "/organisation/self-health");
    assert_eq!(
        amira
            .open(&format!("{acme_path}/organisation/self-health"))
            .await
            .status,
        404
    );

    // The Operator area has no Organisation in the rail, and Projects by their ids.
    let address = "/organisation/self-health";
    let health = open_until_it_shows(&mut amira, address, "too large").await;
    health.shows("<b>Project 1</b>: 1 Event too large");
    assert!(!health.html.contains("Checkout"));
    assert!(!health.html.contains("All Projects"));
    let server_settings = amira.open(&health.link("Settings").unwrap()).await;
    assert_eq!(server_settings.address, "/organisation/settings");
    server_settings.shows("Retention periods");
    assert!(!server_settings.html.contains("Two-factor sign-in"));
    assert!(!server_settings.html.contains("All Projects"));
    let fields = [("event_days", "60"), ("log_days", "14")];
    let saved = amira
        .submit(&server_settings, "Save Retention periods", &fields)
        .await;
    assert_eq!(saved.address, "/organisation/settings");

    // Bo is no Operator.
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    assert_eq!(bo.open(address).await.status, 403);
    assert_eq!(bo.open("/organisation/settings").await.status, 403);
    let globex_settings = format!("/o/{}/organisation/settings", globex.public_id);
    let own = bo.open(&globex_settings).await;
    own.shows("Two-factor sign-in");
    assert!(own.link_in_rail("Operator area").is_none());
}

#[tokio::test]
async fn with_many_organisations_nobody_is_an_operator_unless_the_extension_says_so() {
    // The Extension of `two_organisations` leaves Operators to the core's default.
    let (server, acme, _) = two_organisations().await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let settings = amira
        .open(&format!("/o/{}/organisation/settings", acme.public_id))
        .await;
    settings.shows("Two-factor sign-in");
    assert!(settings.link_in_rail("Operator area").is_none());
    assert_eq!(amira.open("/organisation/self-health").await.status, 403);
    assert_eq!(amira.open("/organisation/settings").await.status, 403);
}

#[tokio::test]
async fn every_link_in_an_email_about_an_organisation_has_it_in_front() {
    const PATH: &str = "/tools/warder";
    let mut mail = MailServer::start();
    let extension = TestExtension::of_many();
    let base_url = "https://example.com/tools/warder";
    let server =
        TestServer::start_with_mail_and_extension_at(&mail, base_url, extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    // Amira's second Organisation, which the links have to name.
    let globex = core.create_organisation("Globex", Owner::User(acme.user_id));
    let globex = format!("{PATH}/o/{}", globex.await.unwrap().public_id);
    let mut amira = Browser::new(&server);
    let sign_in = amira.open(&format!("{PATH}/sign-in")).await;
    let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
    amira.submit(&sign_in, "Sign in", &fields).await;
    let projects = amira.open(&format!("{globex}/projects")).await;
    let fields = [("name", "Shop")];
    let project = amira.submit(&projects, "Create Project", &fields).await;
    let mut emails = Vec::new();

    // A test, and what the Extension says, to an email Channel of Amira's.
    let channels = amira.open(&project.link("Notifications").unwrap()).await;
    let fields = [("name", "Amira’s inbox"), ("to", "member")];
    let added = amira.submit(&channels, "Add email Channel", &fields).await;
    added.shows("The Channel was added.");
    amira.submit(&added, "Send test", &[]).await;
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);
    let message = Message {
        title: "Most Events are taken".to_owned(),
        text: "Look at the plan.".to_owned(),
    };
    core.write(move |change| change.notify(1, &message))
        .await
        .unwrap();
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);

    // Other addresses, which are asked to confirm, and do through the link: one that the mail server refuses, which
    // stops its Channel, and one that stops the emails later.
    let mut added = added;
    for (name, address) in [("Gone", "gone@example.com"), ("Desk", "desk@example.com")] {
        let fields = [("name", name), ("to", "address"), ("email", address)];
        added = amira.submit(&added, "Add email Channel", &fields).await;
        added.shows("The address was asked to confirm.");
        let request = mail.next().await;
        let request = check_links(&server, &mut amira, (PATH, &globex), request).await;
        let confirm = request.link();
        let confirm = confirm.strip_prefix(server.origin()).unwrap();
        let page = amira.open(confirm).await;
        let confirmed = amira.submit(&page, "Yes, send them", &[]).await;
        confirmed.shows("You’re confirmed");
        emails.push(request);
    }
    mail.reply_to("gone@example.com", Some("550 5.1.1 No such user"));
    let fields = [
        ("name", "Everything"),
        ("channel-1", "on"),
        ("channel-2", "on"),
        ("channel-3", "on"),
    ];
    let ruled = amira.submit(&added, "Save new Alert rule", &fields).await;
    ruled.shows("The Alert rule was saved.");
    let event = json!({ "message": "Card declined" });
    let key = Sdk::new(&project).dsn.username().to_owned();
    let dsn = format!("http://{key}@{}{PATH}/1", server.address());
    Sdk::with_dsn(&dsn).capture(&event_id(1), &event).await;
    let waits = "1 Notification with 1 Issue waits.";
    let notifications = format!("{globex}/projects/1/notifications");
    open_until_it_shows(&mut amira, &notifications, waits).await;
    server.clock.advance(Duration::from_secs(60));
    let mut stop = None;
    for _ in 0..3 {
        let email = mail.next().await;
        if email.recipient == "desk@example.com" {
            let mut lines = email.text.lines();
            stop = lines
                .find(|line| line.contains("/emails/stop/"))
                .map(str::to_owned);
        }
        emails.push(check_links(&server, &mut amira, (PATH, &globex), email).await);
    }
    // The Owners are told when an address that had confirmed stops the emails.
    let stop = stop.expect("a link to stop");
    let stop = stop.strip_prefix(server.origin()).unwrap();
    let mut reader = Browser::new(&server);
    let page = reader.open(stop).await;
    reader
        .submit(&page, "Stop emails", &[])
        .await
        .shows("Emails stopped");
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);

    // An Invitation, and the deleted Project, of which Owners are told.
    let members = amira.open(&format!("{globex}/members")).await;
    let fields = [("email", "hana@example.com"), ("role", "viewer")];
    amira.submit(&members, "Send Invitation", &fields).await;
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);
    let settings = amira.open(&format!("{globex}/projects/1/settings")).await;
    let fields = [("name", "Shop"), ("password", PASSWORD)];
    amira.submit(&settings, "Delete Project", &fields).await;
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);

    // Those about her sign-in, which are outside any Organisation.
    let account = amira.open(&format!("{PATH}/account")).await;
    let fields = [("email", "amira@example.org"), ("password", PASSWORD)];
    amira.submit(&account, "Email me a link", &fields).await;
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);
    let mut visitor = Browser::new(&server);
    let forgot = visitor.open(&format!("{PATH}/password")).await;
    let fields = [("email", "amira@example.com")];
    visitor.submit(&forgot, "Email me a link", &fields).await;
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);

    // What the Extension sends: to someone who signs up, and to the Owners of an Organisation that it created.
    let sign_up = visitor.open(&format!("{PATH}/sign-up")).await;
    let fields = [("email", "hana@example.com")];
    visitor.submit(&sign_up, "Email me a link", &fields).await;
    emails.push(check_links(&server, &mut amira, (PATH, &globex), mail.next().await).await);
    let welcome = amira.open(&format!("{PATH}/welcome")).await;
    let fields = [("name", "Initech")];
    let initech = amira.submit(&welcome, "Create Organisation", &fields).await;
    let initech = initech.address.trim_end_matches('/').to_owned();
    emails.push(check_links(&server, &mut amira, (PATH, &initech), mail.next().await).await);

    let subjects: Vec<_> = emails.iter().map(|email| email.subject.as_str()).collect();
    for kind in [
        "Test from Warder for Shop",
        "Most Events are taken in Shop",
        "New Issue in Shop: Card declined",
        "The Channel Gone of Shop was stopped",
        "Join Globex on Warder",
        "deleted the Project Shop",
        "Confirm Notifications from Warder",
        "desk@example.com stopped the Notifications of Globex",
        "Sign up for Warder",
        "Welcome to Initech",
    ] {
        assert!(
            subjects.iter().any(|it| it.contains(kind)),
            "{kind} in {subjects:?}"
        );
    }
    assert_eq!(emails.len(), 14);
}

/// Checks that every link in `email` leads within Warder at `path`: into the Organisation at `organisation`, where it
/// opens for `browser`, or to an address outside any, which is there.
async fn check_links(
    server: &TestServer,
    browser: &mut Browser,
    (path, organisation): (&str, &str),
    email: Email,
) -> Email {
    let mut lines = email.text.lines().map(str::trim);
    let links: Vec<_> = lines
        .by_ref()
        .filter(|line| line.starts_with("http"))
        .collect();
    assert!(!links.is_empty(), "{}", email.text);
    for link in links {
        let address = link.strip_prefix(server.origin()).unwrap();
        assert!(address.starts_with(&format!("{path}/")), "{link}");
        if address.contains("/o/") {
            assert!(address.starts_with(&format!("{organisation}/")), "{link}");
            assert_eq!(browser.open(address).await.status, 200, "{link}");
        } else {
            assert_ne!(get(server.url(address)).await.status(), 404, "{link}");
        }
    }
    email
}

#[tokio::test]
async fn an_extension_can_have_only_those_who_use_2fa_be_operators_as_they_are_at_each_request() {
    let extension = TestExtension::of_many_whose_operators_use_2fa();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let amira_id = acme.user_id;
    extension.name_operators(move |member| member.user_id == amira_id);
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let account = "/account";
    let is_operator = async |amira: &mut Browser| {
        let pages = [
            "/organisation/self-health",
            "/organisation/settings",
            "/installation/people",
        ];
        let mut statuses = Vec::new();
        for page in pages {
            statuses.push(amira.open(page).await.status);
        }
        let opens = statuses.iter().all(|it| *it == 200);
        assert!(
            opens || statuses.iter().all(|it| *it == 403),
            "{statuses:?}"
        );
        let link = amira.open(account).await.link_in_rail("Operator area");
        assert_eq!(link.is_some(), opens);
        opens
    };
    assert!(!is_operator(&mut amira).await);

    let (app, _) = set_up_2fa(&mut amira, &server).await;
    assert!(is_operator(&mut amira).await);

    let page = amira.open(account).await;
    let fields = [("password", PASSWORD), ("code", &*app.next_code(&server))];
    amira.submit(&page, "Turn off 2FA", &fields).await;
    assert!(!is_operator(&mut amira).await);
}
