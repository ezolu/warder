//! First-run setup, signing in and out, and what every page and form has in common.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    time::Duration,
};

use serde_json::json;

use crate::support::{
    authenticator::{Authenticator, recovery_codes, set_up_2fa},
    browser::{Browser, Page, Tag},
    extension::{DOCS_SITE, PAY_SITE, PlacesRule, TestExtension, every_place},
    get,
    mail::MailServer,
    people::{AMIRA, PASSWORD, SETUP_CODE, invite, set_up, shown_link, sign_in},
    process::recovery_link,
    sdk::{Sdk, event_id, log, made_from, open_until_it_shows, open_until_listed},
    server::TestServer,
    soon,
};
use warder::extension::Owner;

const SIGN_IN: [(&str, &str); 2] = [("email", "amira@example.com"), ("password", PASSWORD)];

#[tokio::test]
async fn the_first_person_creates_the_organisation_and_is_signed_in_as_its_owner() {
    let server = TestServer::start().await;
    let mut browser = Browser::new(&server);

    let setup = browser.open("/").await;
    assert_eq!(setup.address, "/setup");
    let dashboard = browser.submit(&setup, "Create Organisation", &AMIRA).await;

    assert_eq!(dashboard.address, "/");
    dashboard.shows_heading("Dashboard");
    dashboard.shows("Acme &#38; Sons");
    dashboard.shows("Amira Khan");
    dashboard.shows_role("Owner");
}

#[tokio::test]
async fn setup_says_what_is_wrong_and_keeps_what_was_typed_except_the_password() {
    let server = TestServer::start().await;
    let mut browser = Browser::new(&server);
    let setup = browser.open("/setup").await;
    let wrong = [
        ("setup_code", SETUP_CODE),
        ("organisation", "Acme \"&\" Sons"),
        ("name", "  "),
        ("email", "amira"),
        ("password", "too short"),
    ];

    let page = browser.submit(&setup, "Create Organisation", &wrong).await;

    assert_eq!(page.status, 422);
    assert_eq!(page.field("organisation").attributes["value"], wrong[1].1);
    assert!(!page.is_wrong("organisation"));
    assert!(page.is_wrong("name") && page.html.contains("Enter a name."));
    assert!(page.field("name").attributes.contains_key("autofocus"));
    assert_eq!(page.field("email").attributes["value"], "amira");
    assert!(page.is_wrong("email") && page.html.contains("Enter an email address"));
    assert!(page.is_wrong("password") && page.html.contains("Use at least 12 characters."));
    assert_eq!(page.field("password").attributes["value"], "");

    let dashboard = browser.submit(&page, "Create Organisation", &AMIRA).await;
    dashboard.shows_heading("Dashboard");
}

/// Whoever opens the address of a new server first, and is not its Operator, must not become its Owner.
#[tokio::test]
async fn setup_makes_nothing_without_the_setup_code() {
    let server = TestServer::start().await;
    let mut browser = Browser::new(&server);
    let mut page = browser.open("/setup").await;

    for wrong in ["", "a guess", &SETUP_CODE[1..]] {
        let mut fields = AMIRA;
        fields[0].1 = wrong;
        page = browser.submit(&page, "Create Organisation", &fields).await;
        assert_eq!(page.status, 422, "{wrong}");
        assert!(page.is_wrong("setup_code"), "{wrong}");
        assert_eq!(browser.open("/").await.address, "/setup");
    }

    // However it is written: people copy it from a terminal, or type it on a phone.
    let mut fields = AMIRA;
    let typed = format!(" {} ", SETUP_CODE.to_uppercase().replace('-', " "));
    fields[0].1 = &typed;
    let dashboard = browser.submit(&page, "Create Organisation", &fields).await;
    dashboard.shows_heading("Dashboard");
}

#[tokio::test]
async fn setup_closes_for_good() {
    let server = TestServer::start().await;
    let mut late = Browser::new(&server);
    let still_open = late.open("/setup").await;
    set_up(&server).await;

    assert_eq!(late.open("/setup").await.address, "/sign-in");
    let mallory = [
        ("setup_code", SETUP_CODE),
        ("organisation", "Mallory Ltd"),
        ("name", "Mallory"),
        ("email", "mallory@example.com"),
        ("password", "mallory's password"),
    ];
    let refused = late.submit(&still_open, "Create Organisation", &mallory);
    let refused = refused.await;
    assert_eq!(refused.status, 409);
    assert!(refused.html.contains("Warder is already set up"));

    let server = server.stop().await.start().await;
    let mut late = late.on(&server);
    let refused = late.submit(&still_open, "Create Organisation", &mallory);
    assert_eq!(refused.await.status, 409);
    let sign_in = late.open("/sign-in").await;
    sign_in.shows("Acme &#38; Sons");
    let nobody = [("email", mallory[3].1), ("password", mallory[4].1)];
    assert_eq!(late.submit(&sign_in, "Sign in", &nobody).await.status, 422);
}

#[tokio::test]
async fn only_one_of_many_who_set_up_at_once_gets_an_organisation() {
    let server = TestServer::start().await;
    let mut people = Vec::new();
    for number in 0..8 {
        let mut browser = Browser::new(&server);
        let setup = browser.open("/setup").await;
        people.push(async move {
            let organisation = format!("Organisation {number}");
            let email = format!("person-{number}@example.com");
            let fields = [
                ("setup_code", SETUP_CODE),
                ("organisation", organisation.as_str()),
                ("name", "Someone"),
                ("email", email.as_str()),
                ("password", PASSWORD),
            ];
            let page = browser.submit(&setup, "Create Organisation", &fields).await;
            (page, organisation, email)
        });
    }
    let people: Vec<_> = people.into_iter().map(tokio::spawn).collect();

    let mut winners = Vec::new();
    for person in people {
        let (page, organisation, email) = person.await.unwrap();
        match page.status {
            200 => winners.push((page, organisation)),
            status => {
                assert_eq!(status, 409);
                let mut browser = Browser::new(&server);
                let sign_in = browser.open("/sign-in").await;
                let fields = [("email", email.as_str()), ("password", PASSWORD)];
                let refused = browser.submit(&sign_in, "Sign in", &fields).await;
                assert_eq!(refused.status, 422, "{email} has a sign-in");
            }
        }
    }
    let [(page, organisation)] = winners.as_slice() else {
        panic!("{} Organisations were made", winners.len());
    };
    page.shows(organisation);
}

#[tokio::test]
async fn signing_out_ends_the_session_and_signing_in_starts_another() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    let mut copied = browser.clone();

    let signed_out = browser.submit(&dashboard, "Sign out", &[]).await;
    assert_eq!(signed_out.address, "/sign-in");
    assert_eq!(browser.open("/").await.address, "/sign-in");
    // The server forgot the session too, not only the browser.
    assert_eq!(copied.open("/").await.address, "/sign-in");

    let before = browser.cookies.clone();
    let dashboard = browser.submit(&signed_out, "Sign in", &SIGN_IN).await;
    assert_eq!(dashboard.address, "/");
    dashboard.shows("Amira Khan");
    // A token that someone else may have put there before is not the one that is signed in.
    assert_ne!(browser.cookies, before);
    assert_eq!(browser.open("/sign-in").await.address, "/");
}

#[tokio::test]
async fn a_wrong_password_and_an_unknown_address_get_the_same_answer() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let mut browser = Browser::new(&server);
    let sign_in = browser.open("/sign-in").await;

    for (email, password) in [
        ("amira@example.com", "not her password"),
        ("nobody@example.com", PASSWORD),
        ("", ""),
    ] {
        let fields = [("email", email), ("password", password)];
        let page = browser.submit(&sign_in, "Sign in", &fields).await;
        assert_eq!(page.status, 422);
        assert!(page.html.contains("Email or password is wrong."));
        assert_eq!(page.field("email").attributes["value"], email);
        assert_eq!(page.field("password").attributes["value"], "");
        assert_eq!(browser.open("/").await.address, "/sign-in");
    }
}

/// Sends `password` for `email` from the page to sign in.
async fn try_password(browser: &mut Browser, page: &Page, email: &str, password: &str) -> Page {
    let fields = [("email", email), ("password", password)];
    browser.submit(page, "Sign in", &fields).await
}

#[track_caller]
fn waits(page: &Page, email: &str) {
    assert_eq!(page.status, 429, "{}", page.html);
    let said = "There were too many wrong passwords for this email address.";
    assert!(page.html.contains(said), "{}", page.html);
    assert_eq!(page.field("email").attributes["value"], email);
}

#[track_caller]
fn is_wrong(page: &Page) {
    assert_eq!(page.status, 422, "{}", page.html);
    assert!(page.html.contains("Email or password is wrong."));
}

/// Guessing is slowed down for each address, the same whether a User has it or not, so the wait says nothing of who has
/// an account.
#[tokio::test]
async fn wrong_passwords_for_an_address_make_it_wait() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let mut browser = Browser::new(&server);
    let page = browser.open("/sign-in").await;
    let minute = Duration::from_secs(60);

    for email in ["amira@example.com", "nobody@example.com"] {
        for _ in 0..10 {
            is_wrong(&try_password(&mut browser, &page, email, "a guess").await);
        }
        // Not even the right one is looked at now, however it is written.
        waits(
            &try_password(&mut browser, &page, email, PASSWORD).await,
            email,
        );
        let shouted = email.to_uppercase();
        waits(
            &try_password(&mut browser, &page, &shouted, PASSWORD).await,
            &shouted,
        );
    }
    // Other addresses do not wait.
    is_wrong(&try_password(&mut browser, &page, "colin@example.com", "a guess").await);

    server.clock.advance(minute - Duration::from_secs(1));
    let amira = "amira@example.com";
    waits(
        &try_password(&mut browser, &page, amira, PASSWORD).await,
        amira,
    );
    server.clock.advance(Duration::from_secs(1));
    let signed_in = try_password(&mut browser, &page, amira, PASSWORD).await;
    assert_eq!(signed_in.address, "/");

    // One more wrong one, and the wait is twice as long.
    let mut browser = Browser::new(&server);
    let page = browser.open("/sign-in").await;
    let nobody = "nobody@example.com";
    is_wrong(&try_password(&mut browser, &page, nobody, "a guess").await);
    waits(
        &try_password(&mut browser, &page, nobody, "a guess").await,
        nobody,
    );
    server.clock.advance(minute);
    waits(
        &try_password(&mut browser, &page, nobody, "a guess").await,
        nobody,
    );
    server.clock.advance(minute);
    is_wrong(&try_password(&mut browser, &page, nobody, "a guess").await);

    // The right password starts the count again.
    let mut other = Browser::new(&server);
    let page = other.open("/sign-in").await;
    for _ in 0..10 {
        is_wrong(&try_password(&mut other, &page, amira, "a guess").await);
    }
    waits(
        &try_password(&mut other, &page, amira, "a guess").await,
        amira,
    );
}

#[tokio::test]
async fn a_session_ends_after_seven_days() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    let week = Duration::from_secs(7 * 24 * 60 * 60);

    server.clock.advance(week - Duration::from_secs(1));
    assert_eq!(browser.open("/").await.address, "/");
    server.clock.advance(Duration::from_secs(1));
    assert_eq!(browser.open("/").await.address, "/sign-in");
    // A form of a page that is still open leads there too.
    let sent = browser.submit(&dashboard, "Sign out", &[]).await;
    assert_eq!(sent.address, "/sign-in");
}

#[tokio::test]
async fn a_session_outlives_a_restart() {
    let server = TestServer::start().await;
    let (browser, _) = set_up(&server).await;
    let server = server.stop().await.start().await;
    let dashboard = browser.on(&server).open("/").await;
    assert_eq!(dashboard.address, "/");
}

#[tokio::test]
async fn someone_who_followed_a_link_reaches_it_after_signing_in() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let mut browser = Browser::new(&server);

    let link = "/?range=7d&text=a%26b+c%2F%C3%A9";
    let sign_in = browser.open(link).await;
    assert!(sign_in.address.starts_with("/sign-in?next="));
    let wrong = [("password", "not her password")];
    let sign_in = browser.submit(&sign_in, "Sign in", &wrong).await;
    assert_eq!(sign_in.status, 422);
    let page = browser.submit(&sign_in, "Sign in", &SIGN_IN).await;

    assert_eq!(page.address, link);
    page.shows_heading("Dashboard");
}

#[tokio::test]
async fn signing_in_never_leads_to_another_site() {
    let server = TestServer::start_at("https://example.com/warder").await;
    set_up(&server).await;
    for elsewhere in [
        "https://evil.example/",
        "//evil.example/",
        "/\\evil.example/",
        "/\t/evil.example/",
        "evil.example",
        "/../other-app",
        "/%2e%2e/other-app",
        "",
    ] {
        let mut browser = Browser::new(&server);
        let sign_in = browser.open("/warder/sign-in").await;
        let fields = [SIGN_IN[0], SIGN_IN[1], ("next", elsewhere)];
        let page = browser.submit(&sign_in, "Sign in", &fields).await;
        assert_eq!(page.address, "/warder/", "{elsewhere:?}");
        page.shows_heading("Dashboard");
    }
}

#[tokio::test]
async fn every_form_is_refused_without_this_browsers_token_or_from_another_site() {
    let mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let mut visitor = Browser::new(&server);
    let setup = visitor.open("/setup").await;
    refuses_forgeries(&server, &visitor, &setup, "Create Organisation").await;

    let (browser, dashboard) = set_up(&server).await;
    refuses_forgeries(&server, &browser, &dashboard, "Sign out").await;
    refuses_forgeries(&server, &browser, &dashboard, "Dark theme").await;
    let sign_in = visitor.open("/sign-in").await;
    refuses_forgeries(&server, &visitor, &sign_in, "Sign in").await;
    let link = recovery_link(server.data_dir(), "amira@example.com").await;
    let password = visitor.open(link.strip_prefix(server.origin()).unwrap());
    let password = password.await;
    refuses_forgeries(&server, &visitor, &password, "Set password").await;

    let forgot = visitor.open("/password").await;
    refuses_forgeries(&server, &visitor, &forgot, "Email me a link").await;
    let members = browser.clone().open("/members").await;
    refuses_forgeries(&server, &browser, &members, "Send Invitation").await;

    // None of it had any effect.
    assert!(mail.is_empty());
    assert_eq!(browser.clone().open("/").await.address, "/");
}

async fn refuses_forgeries(server: &TestServer, browser: &Browser, page: &Page, button: &str) {
    let (action, fields) = page.form(button);
    let mut stranger = Browser::new(server);
    let strangers = stranger.open("/sign-in").await.field("form_token");

    let mut forged = fields.clone();
    for token in [Some(""), Some(strangers.attributes["value"].as_str()), None] {
        match token {
            Some(token) => forged.insert("form_token".to_owned(), token.to_owned()),
            None => forged.remove("form_token"),
        };
        let answer = browser.clone().post(&action, &forged).await;
        assert_eq!(answer.status, 403, "{action} took the token {token:?}");
        assert!(answer.html.contains("The form was not accepted"));
    }

    let mut elsewhere = browser.clone();
    for origin in ["https://evil.example", "null"] {
        elsewhere.origin = origin.to_owned();
        let answer = elsewhere.post(&action, &fields).await;
        assert_eq!(answer.status, 403, "{action} was sent from {origin}");
        // Whoever runs Warder sees what to change.
        assert!(answer.html.contains(server.origin()));
    }

    // What the browser says by itself counts more than a base URL that is not set right.
    for (site, refused) in [
        ("cross-site", true),
        ("same-site", true),
        ("same-origin", false),
    ] {
        elsewhere.fetch_site = Some(site);
        let answer = elsewhere.clone().post(&action, &Default::default()).await;
        let for_its_origin = answer.html.contains("It was not sent from");
        assert_eq!((answer.status, for_its_origin), (403, refused), "{site}");
    }
}

#[tokio::test]
async fn a_form_that_is_too_large_is_refused() {
    let server = TestServer::start().await;
    let mut browser = Browser::new(&server);
    let setup = browser.open("/setup").await;
    let name = "a".repeat(100_000);
    let fields = [("name", name.as_str())];
    let answer = browser.submit(&setup, "Create Organisation", &fields);
    assert_eq!(answer.await.status, 413);
}

#[tokio::test]
async fn the_data_directory_holds_neither_the_password_nor_a_token_nor_a_link() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    let session = browser.cookies["warder_session"].clone();
    let form_token = dashboard.field("form_token").attributes["value"].clone();
    assert_eq!(session.len(), 64);
    assert_ne!(session, form_token);

    let link = recovery_link(server.data_dir(), "amira@example.com").await;
    let invited = invite(&mut browser, "hana@example.com", "viewer").await;
    let links = [link, shown_link(&server, &invited)];
    let [link, invitation] = links.map(|it| it.rsplit_once('/').unwrap().1.to_owned());
    assert_eq!((link.len(), invitation.len()), (64, 64));
    let (_, recovery_codes) = set_up_2fa(&mut browser, &server).await;

    let mut stored = Vec::new();
    for entry in fs::read_dir(server.data_dir()).unwrap() {
        let path = entry.unwrap().path();
        // The socket cannot be read.
        if path.is_file() {
            stored.extend(fs::read(path).unwrap());
        }
    }
    let holds = |text: &str| {
        stored
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    };
    assert!(holds("amira@example.com"));
    assert!(holds("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert!(!holds(PASSWORD));
    for code in recovery_codes {
        assert!(!holds(&code) && !holds(&code.replace('-', "")));
    }
    let bytes = |text: &str| -> Vec<u8> {
        let pairs = text.as_bytes().chunks(2);
        let pairs = pairs.map(|pair| std::str::from_utf8(pair).unwrap());
        pairs
            .map(|pair| u8::from_str_radix(pair, 16).unwrap())
            .collect()
    };
    for secret in [session, form_token, link, invitation] {
        assert!(!holds(&secret));
        let secret = bytes(&secret);
        assert!(!stored.windows(secret.len()).any(|part| part == secret));
    }
}

#[tokio::test]
async fn cookies_are_for_warder_only() {
    for (base_url, attributes) in [
        (
            "http://example.com:8080",
            "Path=/; HttpOnly; SameSite=Lax; Max-Age=604800",
        ),
        (
            "https://example.com/tools/warder/",
            "Path=/tools/warder; HttpOnly; SameSite=Lax; Max-Age=604800; Secure",
        ),
    ] {
        let server = TestServer::start_at(base_url).await;
        let (browser, dashboard) = set_up(&server).await;
        let session = &browser.cookies["warder_session"];
        let expected = format!("warder_session={session}; {attributes}");
        assert_eq!(dashboard.set_cookies, [expected]);
    }
}

/// The Notifications tab of the Project with the page `settings`, with and without Channels, and when a form is refused.
async fn channel_pages(browser: &mut Browser, settings: &Page) -> Vec<Page> {
    let none = browser.open(&settings.link("Notifications").unwrap()).await;
    none.shows("No Channels yet.");
    let fields = [("name", "On call"), ("address", "https://example.com/")];
    let first = browser.submit(&none, "Add webhook Channel", &fields).await;
    let second = browser.submit(&first, "Add webhook Channel", &fields).await;
    second.shows("The Channel was added.");
    // There is no such host in a test.
    let tested = browser.submit(&second, "Send test", &[]).await;
    tested.shows("The host in the address was not found.");
    let mut pages = vec![none, first, second];
    for button in ["Add webhook Channel", "Save Channel"] {
        let fields = [("name", ""), ("address", "nowhere")];
        let refused = browser.submit(&tested, button, &fields).await;
        assert_eq!(refused.status, 422);
        pages.push(refused);
    }
    let fields = [("name", "Paging"), ("channel-1", "on")];
    let ruled = browser
        .submit(&tested, "Save new Alert rule", &fields)
        .await;
    ruled.shows("The Alert rule was saved.");
    for button in ["Save new Alert rule", "Save Alert rule"] {
        let fields = [
            ("name", ""),
            ("new_issues", ""),
            ("regressions", ""),
            ("ended_mutes", ""),
        ];
        let refused = browser.submit(&ruled, button, &fields).await;
        assert_eq!(refused.status, 422);
        pages.push(refused);
    }
    pages.push(browser.submit(&ruled, "Turn off the Alert rule", &[]).await);
    // The Operator's, which is outside any Organisation where there are many.
    let path = settings.address.split("/projects/").next().unwrap();
    let path = path.split("/o/").next().unwrap();
    let organisation = browser.open(&format!("{path}/organisation/settings")).await;
    let muted = browser
        .submit(&organisation, "Mute all Notifications", &[])
        .await;
    pages.push(browser.open(&ruled.address).await);
    pages.push(browser.submit(&muted, "Resume Notifications", &[]).await);
    pages.push(muted);
    pages.push(browser.submit(&ruled, "Delete Alert rule", &[]).await);
    pages.push(ruled);
    for button in ["Turn off", "Save Channel", "Delete Channel"] {
        pages.push(browser.submit(&tested, button, &[]).await);
    }
    pages.push(tested);
    pages
}

/// The pages about an address that confirms where there are many Organisations, and those that its reader opens.
async fn pages_of_addresses(
    server: &TestServer,
    org: &str,
    browser: &mut Browser,
    mail: &mut MailServer,
) -> Vec<Page> {
    let channels = browser
        .open(&format!("{org}/projects/1/notifications"))
        .await;
    let fields = [
        ("name", "Agency"),
        ("to", "address"),
        ("email", "alerts@example.net"),
    ];
    let asked = browser
        .submit(&channels, "Add email Channel", &fields)
        .await;
    asked.shows("The address was asked to confirm.");
    let request = loop {
        let email = mail.next().await;
        if email.recipient == "alerts@example.net" {
            break email;
        }
    };
    let mut lines = request.text.lines().filter(|line| line.starts_with("http"));
    let mut next = || {
        let link = lines.next().unwrap();
        link.strip_prefix(server.origin()).unwrap().to_owned()
    };
    let (confirm, stop) = (next(), next());
    let mut reader = Browser::new(server);
    let asking = reader.open(&confirm).await;
    let confirmed = reader.submit(&asking, "Yes, send them", &[]).await;
    confirmed.shows("You’re confirmed");
    let ended = reader.open(&confirm).await;
    assert_eq!(ended.status, 410);
    let stop_asking = reader.open(&stop).await;
    let stopped = reader.submit(&stop_asking, "Stop emails", &[]).await;
    stopped.shows("Emails stopped");
    let stopped_before = reader.open(&stop).await;
    let stopped_channel = browser.open(&channels.address).await;
    stopped_channel.shows("Stopped by its recipient.");
    let refused = browser
        .submit(&channels, "Add email Channel", &fields)
        .await;
    assert_eq!(refused.status, 422);
    let allowed = reader
        .submit(&stopped_before, "Allow them again", &[])
        .await;
    allowed.shows("Emails allowed again");
    vec![
        asked,
        asking,
        confirmed,
        ended,
        stop_asking,
        stopped,
        stopped_before,
        stopped_channel,
        refused,
        allowed,
    ]
}

/// Every page, and the one for a failure in both frames. A new page goes here too. Some differ if `server`
/// has a mail server.
pub(crate) async fn all_pages(server: &TestServer, mail: Option<&mut MailServer>) -> Vec<Page> {
    all_pages_with(server, mail, None).await
}

/// The same, on a server that holds many Organisations if `many` is its Extension, which then creates Amira's.
pub(crate) async fn all_pages_with(
    server: &TestServer,
    mail: Option<&mut MailServer>,
    many: Option<&TestExtension>,
) -> Vec<Page> {
    let path = server.base_path();
    let mut visitor = Browser::new(server);
    let setup = visitor.open(&format!("{path}/setup")).await;
    let (wrong, (mut browser, dashboard)) = match many {
        None => {
            let wrong = visitor.submit(&setup, "Create Organisation", &[]).await;
            (wrong, set_up(server).await)
        }
        Some(extension) => {
            let owner = Owner::New {
                name: "Amira Khan".to_owned(),
                email: "amira@example.com".to_owned(),
                password: PASSWORD.to_owned(),
            };
            let core = extension.core();
            let created = core.create_organisation("Acme & Sons", owner).await;
            let amira = created.unwrap().user_id;
            // So that the Operator's pages are among them.
            extension.name_operators(move |member| member.user_id == amira);
            let mut browser = Browser::new(server);
            let sign_in = browser.open(&format!("{path}/sign-in")).await;
            let wrong = browser.submit(&sign_in, "Sign in", &[]).await;
            let dashboard = browser.submit(&sign_in, "Sign in", &SIGN_IN).await;
            dashboard.shows_heading("Dashboard");
            (wrong, (browser, dashboard))
        }
    };
    // The start of the addresses of the Organisation's pages.
    let org = dashboard.address.trim_end_matches('/').to_owned();
    let is_many = many.is_some();
    let no_projects = browser.open(&format!("{org}/projects")).await;
    let fields = [("name", "Checkout")];
    let project = browser.submit(&dashboard, "Create Project", &fields).await;
    let unnamed = browser.submit(&project, "Save name", &[("name", "")]).await;
    let fields = [("rate_limit", "none")];
    let wrong_limit = browser.submit(&project, "Save limit", &fields).await;
    let channels = channel_pages(&mut browser, &project).await;
    let projects = browser.open(&format!("{org}/projects")).await;
    let unnamed_too = browser.submit(&projects, "Create Project", &[]).await;
    let no_issues = browser.open(&format!("{org}/projects/1/issues")).await;
    let frames =
        json!([{ "function": "serve" }, { "function": "pay", "in_app": true, "vars": { "a": 1 } }]);
    let event = json!({
        "message": "Not paid",
        "tags": { "region": "eu" },
        "exception": [{ "type": "Cause" }, { "type": "It broke", "stacktrace": { "frames": frames } }],
        "breadcrumbs": vec![json!({ "message": "Opened the cart", "level": "error" }); 21],
        "request": { "url": "https://example.com/pay" },
        "user": { "id": 42 },
        "contexts": { "os": { "name": "Linux" }, "trace": { "trace_id": event_id(1) } },
        "extra": { "attempt": 3 },
    });
    let key = Sdk::new(&project).dsn.username().to_owned();
    let dsn = format!("http://{key}@{}{path}/1", server.address());
    Sdk::with_dsn(&dsn).capture(&event_id(1), &event).await;
    let no_logs = browser.open(&format!("{org}/projects/1/logs")).await;
    let mut more = log(0.0, "Paid");
    more["trace_id"] = event_id(1).into();
    // More than one page.
    Sdk::with_dsn(&dsn).log(&vec![more; 101]).await;
    let logs = format!("{org}/projects/1/logs");
    let logs = open_until_it_shows(&mut browser, &logs, "Paid").await;
    let all_logs = browser.open(&format!("{org}/logs")).await;
    let older_logs = browser.open(&all_logs.link("Older Logs").unwrap()).await;
    let one_log = browser.open(&logs.logs()[0].link).await;
    let found_logs = browser.submit(&logs, "Search", &[("q", "paid")]).await;
    let found_log = browser.open(&found_logs.logs()[0].link).await;
    let unfound_logs = browser.submit(&all_logs, "Search", &[("q", "lost")]).await;
    let fields = [("name", "Payments")];
    let saved_search = browser.submit(&found_logs, "Save search", &fields).await;
    let name_taken = browser.submit(&found_logs, "Save search", &fields).await;
    let no_patterns = browser.open(&logs.link("Patterns").unwrap()).await;
    let template = made_from(0.0, "Paid {order}");
    Sdk::with_dsn(&dsn).log(&[template]).await;
    let patterns = format!("{org}/logs?view=patterns&order=newest");
    let patterns = open_until_it_shows(&mut browser, &patterns, "Paid {order}").await;
    let no_stream = browser.open(&no_patterns.link("Stream").unwrap()).await;
    let stream = browser.open(&all_logs.link("Stream").unwrap()).await;
    let fields = [("from", "2029-12-31T00:00"), ("until", "2029-12-31T12:00")];
    let stream_is_over = browser.submit(&stream, "Use these dates", &fields).await;
    let wrong_search = browser.submit(&logs, "Search", &[("q", "(")]).await;
    let fields = [("from", "2029-12-31T00:00"), ("until", "never")];
    let wrong_dates = browser.submit(&logs, "Use these dates", &fields).await;
    let cron_monitors = format!("{org}/projects/1/cron-monitors");
    let mut scheduled = vec![browser.open(&cron_monitors).await];
    scheduled[0].shows("No Cron Monitors yet");
    // More than one page of them, and of the runs of the last.
    for number in 0..51 {
        for (slug, environment) in [(number, "production"), (50, "staging")] {
            Sdk::with_dsn(&dsn)
                .check_in(&json!({
                    "monitor_slug": format!("job-{slug:02}"), "status": "ok", "environment": environment,
                    "monitor_config": { "schedule": { "type": "crontab", "value": "@daily" } },
                }))
                .await;
        }
    }
    let last = format!("{cron_monitors}?after=job-49");
    let last = open_until_it_shows(&mut browser, &last, "production").await;
    let runs = browser.open(&last.link_of_row("job-50").unwrap()).await;
    let staging = runs.link("staging").unwrap();
    let staging = open_until_it_shows(&mut browser, &staging, "Older runs").await;
    scheduled.extend(channels);
    scheduled.push(browser.open(&staging.link("Older runs").unwrap()).await);
    let first = browser.open(&cron_monitors).await;
    first.shows("More Cron Monitors");
    let none = browser.open(&format!("{cron_monitors}?after=z")).await;
    none.shows("No more Cron Monitors");
    let failures = format!("{cron_monitors}?only=failures");
    let no_failures = browser.open(&failures).await;
    no_failures.shows("No failures in the last 24 hours");
    scheduled.push(no_failures);
    scheduled.extend([last, runs, staging, first, none]);
    let address = format!("{org}/projects/1/issues");
    let issues = open_until_it_shows(&mut browser, &address, "It broke").await;
    let issue = browser.open(&format!("{address}/1")).await;
    assert!(issue.has_line("This Event"), "{issue}");
    let traced_log = browser.open(&issue.logs()[0].link).await;
    assert_eq!(traced_log.trace_issues()[0].0, "It broke");
    // More than one page.
    for number in 0..50 {
        let title = format!("More {number}");
        let event = json!({
            "message": title, "fingerprint": [title], "environment": "test", "release": "1",
        });
        let id = event_id(1000 + number);
        Sdk::with_dsn(&dsn).capture(&id, &event).await;
    }
    let all_issues = format!("{org}/issues");
    let all_issues = open_until_listed(&mut browser, &all_issues, "More 49").await;
    let preview = browser.open(&all_issues.issues()[0].link).await;
    let preview_of_stack = browser.open(&format!("{address}?preview=1")).await;
    let older_issues = browser
        .open(&all_issues.link("Older Issues").unwrap())
        .await;
    let fields = [("q", "lost"), ("environment", "test")];
    let unfound_issues = browser.submit(&all_issues, "Search", &fields).await;
    let wrong_issues = browser.submit(&issues, "Search", &[("q", "a:")]).await;
    let resolved_issues = browser.open(&issues.link("Resolved").unwrap()).await;
    let resolved_issue = browser.submit(&issue, "Resolve now", &[]).await;
    resolved_issue.shows("will reopen it.");
    let changed_issue = browser.submit(&issue, "Resolve now", &[]).await;
    let changed_preview = browser.submit(&preview_of_stack, "Resolve now", &[]).await;
    for page in [&changed_issue, &changed_preview] {
        assert_eq!(page.status, 409);
    }
    let fields = [("until", "2030-01-02T00:00")];
    let muted_issue = browser.submit(&resolved_issue, "Mute until then", &fields);
    let muted_issue = muted_issue.await;
    muted_issue.shows("It is muted until");
    let wrong_mutes = [
        ("Mute until then", "until"),
        ("Mute until that many", "events"),
    ];
    let mut wrong_mute = Vec::new();
    for (button, field) in wrong_mutes {
        let fields = [(field, "never"), ("within", "3600")];
        for page in [&muted_issue, &preview_of_stack] {
            let refused = browser.submit(page, button, &fields).await;
            assert_eq!(refused.status, 422);
            wrong_mute.push(refused);
        }
    }
    let select_all = all_issues.link("Select all on this page").unwrap();
    let all_selected = browser.open(&select_all).await;
    let selected = ["More 1", "More 2"];
    let mut many = Vec::new();
    for (button, field) in [
        ("Mute selected until then", "until"),
        ("Mute selected until that many", "events"),
    ] {
        let fields = [(field, "never"), ("within", "3600")];
        let refused = browser
            .act_on(&all_issues, &selected, button, &fields)
            .await;
        assert_eq!(refused.status, 422);
        many.push(refused);
    }
    // One that the page does not have stays selected.
    let (action, fields) = older_issues.form("Resolve selected");
    let fields = fields.iter().map(|(name, value)| (&name[..], &value[..]));
    let fields = fields.filter(|(name, _)| !["action", "until"].contains(name));
    let gone = [("action", "mute_until"), ("until", ""), ("issue", "999:1")];
    let fields: Vec<_> = fields.chain(gone).collect();
    many.push(browser.post_all(&action, &fields).await);
    assert!(many[2].html.contains("not on this page any more"));
    let button = "Resolve selected";
    let done = browser.act_on(&all_issues, &selected, button, &[]).await;
    done.shows("2 Issues were resolved");
    many.extend([all_selected, done]);
    let no_labels = browser.open(&issues.link("Labels").unwrap()).await;
    no_labels.shows("No Labels yet");
    let mut labelled = vec![no_labels];
    for (page, name) in [(&muted_issue, "Checkout"), (&preview_of_stack, "Till")] {
        for name in ["", name] {
            let added = browser.submit(page, "Add Label", &[("name", name)]).await;
            assert_eq!(added.status, if name.is_empty() { 422 } else { 200 });
            labelled.push(added);
        }
    }
    let labels = browser.open(&issues.link("Labels").unwrap()).await;
    labelled.push(browser.submit(&labels, "Save name", &[("name", "")]).await);
    labelled.push(labels);
    for label in [1, 99] {
        let filtered = format!("{org}/issues?state=all&label={label}");
        labelled.push(browser.open(&filtered).await);
    }
    for had in ["new", "regression", "events"] {
        let counted = format!("{org}/issues?had={had}&start=2029-12-31&end=2030-01-02");
        let counted = browser.open(&counted).await;
        counted.shows("Show any time");
        labelled.push(counted);
    }
    Sdk::with_dsn(&dsn)
        .check_in(&json!({
            "monitor_slug": "failing", "status": "error",
            "monitor_config": { "schedule": { "type": "crontab", "value": "@daily" } },
        }))
        .await;
    let failing = format!("{address}?q=failing");
    let failing = open_until_it_shows(&mut browser, &failing, "1 failure").await;
    let failing = browser.open(&failing.issues()[0].link).await;
    let failing_issue = browser.open(&failing.link("Open Issue").unwrap()).await;
    let its_runs = failing_issue.link("Runs in production").unwrap();
    let its_runs = browser.open(&its_runs).await;
    its_runs.shows("The Issue of this job in production is open.");
    let failures = browser.open(&failures).await;
    failures.shows("Last failure");
    scheduled.push(failures);
    let new = browser.open(&format!("{cron_monitors}/new")).await;
    let button = "Create Cron Monitor";
    for fields in [
        &[("schedule", "interval"), ("every", "0")][..],
        &[("slug", "manual")],
    ] {
        let refused = browser.submit(&new, button, fields).await;
        assert_eq!(refused.status, 422);
        scheduled.push(refused);
    }
    let fields = [("slug", "manual"), ("crontab", "@daily")];
    let created = browser.submit(&new, button, &fields).await;
    created.shows("Waiting for the first Check-in");
    for fields in [("schedule", "interval"), ("crontab", "never")] {
        let fields = [("every", "0"), fields];
        let refused = browser.submit(&created, "Save schedule", &fields).await;
        assert_eq!(refused.status, 422);
        scheduled.push(refused);
    }
    let stopped = browser.submit(&its_runs, "Stop expecting runs", &[]).await;
    stopped.shows("Not expecting runs since");
    let deleted = browser.submit(&its_runs, "Delete Cron Monitor", &[]).await;
    deleted.shows("The Cron Monitor was deleted.");
    let issue_of_deleted = browser.open(&failing_issue.address).await;
    issue_of_deleted.shows("Its Cron Monitor was deleted");
    scheduled.extend([failing, failing_issue, its_runs, new, created]);
    scheduled.extend([stopped, deleted, issue_of_deleted]);
    let own_code = issue.link("Only own code").unwrap();
    let event = browser
        .open(&issue.link("Link to this Event").unwrap())
        .await;
    // Refused, and so there is a line about it on each page of the Project.
    let dropped = json!({ "quantity": 2, "category": "error", "reason": "sample_rate" });
    let envelope = format!(
        "{{}}\n{{\"type\":\"client_report\"}}\n{{\"discarded_events\":[{dropped}]}}\n\
        {{\"type\":\"event\"}}\n{}",
        "a".repeat(1024 * 1024 + 1)
    );
    assert_eq!(Sdk::with_dsn(&dsn).send(envelope).await.status, 413);
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(10));
    let refused = open_until_it_shows(&mut browser, &address, "1 Event too large").await;
    let settings = format!("{org}/projects/1/settings");
    let dropped = open_until_it_shows(&mut browser, &settings, "2 Events").await;
    let self_health = format!("{path}/organisation/self-health");
    let self_health = open_until_it_shows(&mut browser, &self_health, "1 Event too large").await;
    let projects = browser.open(&format!("{org}/projects")).await;
    let old = browser
        .submit(&projects, "Create Project", &[("name", "Old")])
        .await;
    let archived = browser.submit(&old, "Archive Project", &[]).await;
    archived.shows("Archived on");
    let not_renamed = browser.submit(&old, "Save name", &[("name", "New")]).await;
    assert_eq!(not_renamed.status, 409);
    let all_archived = browser.open(&format!("{org}/projects?show=archived")).await;
    let archived_issues = browser.open(&format!("{org}/projects/2/issues")).await;
    let typed = [("name", "Wrong"), ("password", PASSWORD)];
    let not_deleted = browser.submit(&archived, "Delete Project", &typed).await;
    assert_eq!(not_deleted.status, 422);
    let typed = [("name", "Old"), ("password", PASSWORD)];
    let pending = browser.submit(&archived, "Delete Project", &typed).await;
    pending.shows("Restore");
    let typed = [("name", "Wrong"), ("password", PASSWORD)];
    let not_purged = browser.submit(&pending, "Delete permanently", &typed).await;
    assert_eq!(not_purged.status, 422);
    let closed = browser.open(&format!("{org}/projects/2/issues")).await;
    assert_eq!(closed.status, 404);
    scheduled.extend([
        self_health,
        archived,
        not_renamed,
        all_archived,
        archived_issues,
        not_deleted,
        pending,
        not_purged,
        closed,
    ]);
    let without_key = browser.submit(&project, "Revoke key", &[]).await;
    let link = recovery_link(server.data_dir(), "amira@example.com").await;
    let password = visitor.open(link.strip_prefix(server.origin()).unwrap());
    let password = password.await;
    password.shows("Set a new password");
    let wrong_password = visitor.submit(&password, "Set password", &[]).await;
    let forgot = visitor.open(&format!("{path}/password")).await;
    let mut pages = Vec::new();
    if forgot.offers("Email me a link") {
        let fields = [("email", "amira@example.com")];
        for fields in [&fields[..], &[]] {
            pages.push(visitor.submit(&forgot, "Email me a link", fields).await);
        }
    }
    let members = browser.open(&format!("{org}/members")).await;
    let can_email = members.offers("Send Invitation");
    let button = if can_email { "Send" } else { "Create" };
    for (email, status) in [("", 422), ("hana@example.com", 200)] {
        let fields = [("email", email), ("role", "viewer")];
        let invited = browser.submit(&members, button, &fields).await;
        assert_eq!(invited.status, status);
        pages.push(invited);
    }
    if !can_email {
        let invitation = shown_link(server, &pages[pages.len() - 1]);
        let invitation = visitor.open(&invitation).await;
        pages.push(visitor.submit(&invitation, "Join", &[]).await);
        assert_eq!(pages[pages.len() - 1].status, 422);
        let fields = [("name", "Hana"), ("password", PASSWORD)];
        let mut hana = visitor.clone();
        hana.submit(&invitation, "Join", &fields).await;
        pages.push(invitation);
        pages.extend(pages_about_2fa(server, &org, &mut browser, Some(hana)).await);
        // Where there are many Organisations, the Account is outside them, and has nothing about leaving.
        let only_owner = match is_many {
            false => Some(browser.open(&format!("{path}/account")).await),
            true => None,
        };
        if let Some(only_owner) = &only_owner {
            only_owner.shows("You are the only Owner");
        }
        let two_members = browser.open(&format!("{org}/members")).await;
        let two_owners = browser.submit(&two_members, "Make Owner", &[]).await;
        two_owners.shows("Hana is now an Owner.");
        let mut leaving = Vec::new();
        if !is_many {
            let account = browser.open(&format!("{path}/account")).await;
            let not_left = browser.submit(&account, "Leave Organisation", &[]).await;
            assert_eq!(not_left.status, 422);
            leaving.extend([account, not_left]);
        }
        let removed = browser.submit(&two_owners, "Remove Member", &[]).await;
        removed.shows("The Member was removed.");
        let no_owner = browser.submit(&two_owners, "Step down to Admin", &[]).await;
        assert_eq!(no_owner.status, 409);
        pages.extend(only_owner);
        pages.extend([two_members, two_owners]);
        pages.extend(leaving);
        pages.extend([removed, no_owner]);
        let left = format!("{path}/sign-in?after=left");
        pages.push(visitor.open(&left).await);
    }
    let account = browser.open(&format!("{path}/account")).await;
    for (name, status) in [("", 422), ("Amira Khan", 200)] {
        let fields = [("name", name)];
        let saved = browser.submit(&account, "Save name", &fields).await;
        assert_eq!(saved.status, status);
        pages.push(saved);
    }
    for (new, status) in [("", 422), (PASSWORD, 200)] {
        let fields = [("current_password", PASSWORD), ("new_password", new)];
        let changed = browser.submit(&account, "Change password", &fields).await;
        assert_eq!(changed.status, status);
        pages.push(changed);
    }
    if let Some(mail) = mail {
        pages.extend(pages_about_2fa(server, &org, &mut browser, None).await);
        for (email, status) in [("", 422), ("amira@example.org", 200)] {
            let fields = [("email", email), ("password", PASSWORD)];
            let account = browser.open(&format!("{path}/account")).await;
            let asked = browser.submit(&account, "Email me a link", &fields).await;
            assert_eq!(asked.status, status);
            pages.push(asked);
        }
        let link = loop {
            let email = mail.next().await;
            if email.recipient == "amira@example.org" {
                break email.link();
            }
        };
        let link = link.strip_prefix(server.origin()).unwrap();
        let confirm = browser.open(link).await;
        let moved = browser.submit(&confirm, "Use this address", &[]).await;
        moved.shows("Your address is now amira@example.org.");
        let ended = browser.open(link).await;
        assert_eq!(ended.status, 410);
        pages.extend([confirm, moved, ended]);
        if is_many {
            pages.extend(pages_of_addresses(server, &org, &mut browser, mail).await);
        }
    }
    pages.push(account);
    pages.push(visitor.open(&format!("{path}/invitations/ended")).await);
    if server.routes().iter().any(|route| route == "GET /billing") {
        pages.extend(pages_of_the_extension(&mut browser, &mut visitor, path, &org).await);
    }
    pages.push(members);
    pages.extend(wrong_mute);
    pages.extend(many);
    pages.extend(labelled);
    pages.extend(scheduled);
    pages.extend([
        muted_issue,
        forgot,
        visitor.open(&format!("{path}/sign-in?after=reset")).await,
        password,
        wrong_password,
        visitor.open(&format!("{path}/password/ended")).await,
        browser.open(&format!("{path}/")).await,
        no_projects,
        project,
        unnamed,
        wrong_limit,
        projects,
        unnamed_too,
        without_key,
        no_issues,
        issues,
        all_issues,
        preview,
        traced_log,
        preview_of_stack,
        older_issues,
        unfound_issues,
        wrong_issues,
        resolved_issues,
        resolved_issue,
        changed_issue,
        changed_preview,
        refused,
        dropped,
        no_logs,
        logs,
        all_logs,
        older_logs,
        one_log,
        found_logs,
        found_log,
        unfound_logs,
        saved_search,
        name_taken,
        no_patterns,
        patterns,
        no_stream,
        stream,
        stream_is_over,
        wrong_search,
        wrong_dates,
        browser.open(&own_code).await,
        issue,
        event,
        visitor.open(&format!("{path}/?range=7d")).await,
        visitor.open(&format!("{path}/nothing")).await,
        browser.open(&format!("{path}/nothing")).await,
        browser.open(&format!("{path}/sign-out")).await,
        setup,
        wrong,
        dashboard,
    ]);
    pages
}

/// The addresses of the pages that [`TestExtension`] adds.
const OF_THE_EXTENSION: [&str; 6] = [
    "/plans",
    "/welcome",
    "/billing",
    "/installation/plans",
    "/installation/people",
    "/sign-up",
];

/// Those that [`TestExtension`] adds, for someone signed out and for Amira in `browser`.
async fn pages_of_the_extension(
    browser: &mut Browser,
    visitor: &mut Browser,
    path: &str,
    org: &str,
) -> Vec<Page> {
    let mut pages = vec![visitor.open(&format!("{path}/plans")).await];
    let sign_up = visitor.open(&format!("{path}/sign-up")).await;
    let wrong = visitor.submit(&sign_up, "Email me a link", &[]).await;
    assert_eq!(wrong.status, 422);
    let ended = visitor.open(&format!("{path}/sign-up/none")).await;
    assert_eq!(ended.status, 410);
    let welcome = browser.open(&format!("{path}/welcome")).await;
    let unnamed = browser.submit(&welcome, "Create Organisation", &[]).await;
    assert_eq!(unnamed.status, 422);
    pages.extend([sign_up, wrong, ended, unnamed]);
    for address in OF_THE_EXTENSION.iter().chain(&["/billing/1", "/billing/2"]) {
        let start = if address.starts_with("/billing") {
            org
        } else {
            path
        };
        pages.push(browser.open(&format!("{start}{address}")).await);
    }
    let billing = browser.open(&format!("{org}/billing")).await;
    for plan in ["large", "huge"] {
        pages.push(
            browser
                .submit(&billing, "Choose plan", &[("plan", plan)])
                .await,
        );
    }
    pages
}

/// Those that 2FA adds or changes, for Amira, who uses `amira`, and for another Owner if there is one. Hers is off again at
/// the end.
async fn pages_about_2fa(
    server: &TestServer,
    org: &str,
    amira: &mut Browser,
    other: Option<Browser>,
) -> Vec<Page> {
    let path = server.base_path();
    let settings = format!("{org}/organisation/settings");
    let optional = amira.open(&settings).await;
    let by_choice = amira.open(&format!("{path}/account/2fa")).await;
    amira.submit(&optional, "Require 2FA", &[]).await;
    let must = amira.open(&format!("{org}/projects")).await;
    must.shows("requires 2FA");
    let nowhere = amira.open(&format!("{path}/nothing")).await;
    let wrong = amira.submit(&must, "Turn on 2FA", &[]).await;
    assert_eq!(wrong.status, 422);
    let fields = [
        ("password", PASSWORD),
        ("code", &*Authenticator::scan(&must).code(server)),
    ];
    let codes = amira.submit(&must, "Turn on 2FA", &fields).await;
    let recovery = recovery_codes(&codes);
    let required = amira.open(&settings).await;
    let mut pages = Vec::new();
    let account = amira.open(&format!("{path}/account")).await;
    for button in ["Make new codes", "Turn off 2FA", "Change password"] {
        let fields = [
            ("password", PASSWORD),
            ("current_password", PASSWORD),
            ("new_password", PASSWORD),
        ];
        let refused = amira.submit(&account, button, &fields).await;
        assert_eq!(refused.status, 422);
        pages.push(refused);
    }
    if let Some(mut other) = other {
        set_up_2fa(&mut other, server).await;
        let members = amira.open(&format!("{org}/members")).await;
        let turned_off = amira.submit(&members, "Turn off 2FA", &[]).await;
        turned_off.shows("They have to set up 2FA again");
        pages.extend([members, turned_off]);
    }

    let mut visitor = Browser::new(server);
    let sign_in = visitor.open(&format!("{path}/sign-in")).await;
    let challenge = visitor.submit(&sign_in, "Sign in", &SIGN_IN).await;
    let with_recovery = challenge.link("Use a recovery code").unwrap();
    let with_recovery = visitor.open(&with_recovery).await;
    let wrong_code = visitor.submit(&with_recovery, "Sign in", &[]).await;
    assert_eq!(wrong_code.status, 422);
    let again = visitor.open(&format!("{path}/sign-in?after=again")).await;
    again.shows("Start again");

    let not_required = amira.submit(&required, "Stop requiring 2FA", &[]).await;
    let fields = [("password", PASSWORD), ("code", &*recovery[0])];
    let off = amira.submit(&account, "Turn off 2FA", &fields).await;
    off.shows("2FA is off.");
    pages.extend([optional, by_choice, must, nowhere, wrong, codes, required]);
    pages.extend([account, challenge, with_recovery, wrong_code, again]);
    pages.extend([not_required, off]);
    pages
}

#[tokio::test]
async fn behind_a_proxy_every_link_and_form_keeps_the_path_of_the_base_url() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail_at(&mail, "https://example.com/tools/warder").await;
    let mut linked = std::collections::BTreeSet::new();
    for page in all_pages(&server, Some(&mut mail)).await {
        for tag in page.tags() {
            for name in ["href", "src", "action", "data-live"] {
                if let Some(link) = tag.attributes.get(name)
                    && !link.starts_with('#')
                {
                    assert!(
                        link.starts_with("/tools/warder/"),
                        "{link} on {}",
                        page.address
                    );
                    linked.insert((tag.name.clone(), link.clone()));
                }
            }
        }
    }
    // Each is there, whether the proxy passes the path on or removes it.
    for (tag, link) in linked {
        let short = link.strip_prefix("/tools/warder").unwrap();
        for address in [link.as_str(), short] {
            let status = get(server.url(address)).await.status();
            match tag.as_str() {
                "form" => assert_ne!(status, 500),
                // The one for the script is on a `div`.
                "a" | "div" => assert!(status == 200 || status == 303, "{address}: {status}"),
                _ => assert_eq!(status, 200, "{address}"),
            }
        }
    }
    let up = get(server.url("/tools/warder/up")).await;
    assert_eq!(
        (up.status().as_u16(), up.text().await.unwrap().as_str()),
        (200, "ok\n")
    );
    assert_eq!(get(server.url("/tools/warder")).await.status(), 303);
    assert_eq!(get(server.url("/tools/warders/up")).await.status(), 404);
}

#[tokio::test]
async fn with_many_organisations_every_link_to_a_page_of_one_has_it_in_front() {
    const BASE_URL: &str = "https://example.com/tools/warder";
    let mut mail = MailServer::start();
    for with_mail in [true, false] {
        // With something in every place of the core's pages too.
        let extension = TestExtension::of_many();
        extension.fill(PlacesRule::AreNow(every_place()));
        let server = match with_mail {
            true => {
                let extension = extension.clone();
                TestServer::start_with_mail_and_extension_at(&mail, BASE_URL, extension).await
            }
            false => TestServer::start_at_with_extension(BASE_URL, extension.clone()).await,
        };
        let mail = with_mail.then_some(&mut mail);
        let pages = all_pages_with(&server, mail, Some(&extension)).await;
        let start = pages.last().unwrap().address.clone();
        let organisation = start.strip_suffix('/').unwrap();
        assert!(
            organisation.starts_with("/tools/warder/o/"),
            "{organisation}"
        );
        let mut linked = std::collections::BTreeSet::new();
        for page in &pages {
            for tag in page.tags() {
                for name in ["href", "src", "action", "data-live"] {
                    let Some(link) = tag.attributes.get(name) else {
                        continue;
                    };
                    if link.starts_with('#')
                        || [PAY_SITE, DOCS_SITE].iter().any(|it| link.starts_with(it))
                    {
                        continue;
                    }
                    assert!(
                        link.starts_with("/tools/warder/"),
                        "{link} on {}",
                        page.address
                    );
                    if link.starts_with("/tools/warder/o/") {
                        let of_amiras = link.starts_with(&format!("{organisation}/"));
                        assert!(of_amiras, "{link} on {}", page.address);
                    } else {
                        linked.insert((tag.name.clone(), link.clone(), page.address.clone()));
                    }
                }
            }
        }
        // An Organisation's page without it in front is not found, before anything else is looked at.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for (tag, link, page) in linked {
            let request = match tag.as_str() {
                "form" => client.post(server.url(&link)),
                _ => client.get(server.url(&link)),
            };
            let status = request.send().await.unwrap().status();
            assert_ne!(status, 404, "{link} on {page}");
        }
    }
}

#[tokio::test]
async fn pages_only_use_files_of_their_own_and_a_script_only_where_it_is_needed() {
    // With something in every place of the core's pages too.
    let extension = TestExtension::new();
    extension.fill(PlacesRule::AreNow(every_place()));
    let server = TestServer::start_with_extension(extension).await;
    has_what_every_page_needs(&server, None).await;
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    has_what_every_page_needs(&server, Some(&mut mail)).await;
}

async fn has_what_every_page_needs(server: &TestServer, mail: Option<&mut MailServer>) {
    // Each file of icons, once: every icon of every page would be a connection, and a computer has only so many ports.
    let mut files = std::collections::HashMap::new();
    for page in all_pages(server, mail).await {
        let policy = "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; \
            form-action 'self'; frame-ancestors 'none'; base-uri 'none'";
        // The Stream, the lists of Issues and the Dashboard with figures.
        let script: Option<&[&str]> = match page.live() {
            Some(_) => Some(&["/assets/live."]),
            None if page.has_issue_list() => {
                Some(&["/assets/preview.", "/assets/keys.", "/assets/charts."])
            }
            None => (!page.figures().is_empty()).then_some(&["/assets/charts."]),
        };
        let policy = match script.is_some() {
            true => format!("{policy}; script-src 'self'; connect-src 'self'"),
            false => policy.to_owned(),
        };
        // Forms on the Extension's own pages may lead to the site that it lists, and nowhere else.
        let path = page.address.split('?').next().unwrap();
        let is_extensions = page.status != 404
            && OF_THE_EXTENSION
                .iter()
                .any(|it| path == *it || path.starts_with(&format!("{it}/")));
        let policy = match is_extensions {
            true => policy.replace(
                "form-action 'self'",
                &format!("form-action 'self' {PAY_SITE}"),
            ),
            false => policy,
        };
        assert_eq!(page.headers["content-security-policy"], policy);
        assert_eq!(page.headers["x-content-type-options"], "nosniff");
        assert_eq!(page.headers["referrer-policy"], "same-origin");
        assert_eq!(page.headers["cache-control"], "no-store");

        let tags = page.tags();
        let mut ids = Vec::new();
        for tag in &tags {
            assert!(tag.name != "style", "{tag:?}");
            if tag.name == "script" {
                let script = script.unwrap_or_else(|| panic!("{tag:?} on {}", page.address));
                let src = &tag.attributes["src"];
                assert!(script.iter().any(|it| src.starts_with(it)), "{tag:?}");
            }
            let blocked = |name: &String| name == "style" || name.starts_with("on");
            assert!(!tag.attributes.keys().any(blocked), "{tag:?}");
            if let Some(id) = tag.attributes.get("id") {
                assert!(!ids.contains(id), "{id} is twice on {}", page.address);
                ids.push(id.clone());
            }
            if tag.name == "form" {
                assert_eq!(tag.attributes["method"], "post");
            }
        }
        let count = |name: &str| tags.iter().filter(|tag| tag.name == name).count();
        let names = page.field_names().into_iter();
        let tokens = names.filter(|name| name == "form_token").count();
        assert_eq!(count("form"), tokens, "{}", page.address);
        assert_eq!((count("h1"), count("main")), (1, 1), "{}", page.address);

        for tag in tags {
            let refers = [
                "for",
                "aria-describedby",
                "aria-labelledby",
                "popovertarget",
            ];
            for id in refers.iter().filter_map(|name| tag.attributes.get(*name)) {
                assert!(ids.contains(id), "nothing has the id {id}: {tag:?}");
            }
            if tag.name == "use" {
                let (file, icon) = tag.attributes["href"].split_once('#').unwrap();
                if !files.contains_key(file) {
                    let got = get(server.url(file)).await;
                    let keeps = "public, max-age=31536000, immutable";
                    assert_eq!(got.headers()["cache-control"], keeps);
                    files.insert(file.to_owned(), got.text().await.unwrap());
                }
                let icons = &files[file];
                assert!(icons.contains(&format!("id=\"{icon}\"")), "no icon {icon}");
            }
        }
    }
}

#[tokio::test]
async fn a_browser_keeps_its_theme_signed_in_or_not() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    assert_eq!(dashboard.theme(), "system");

    let page = browser.open("/?range=7d").await;
    let dark = browser
        .submit(&page, "Dark theme", &[("theme", "dark")])
        .await;
    assert_eq!(
        (dark.address.as_str(), dark.theme().as_str()),
        ("/?range=7d", "dark")
    );
    let signed_out = browser.submit(&dark, "Sign out", &[]).await;
    assert_eq!(signed_out.theme(), "dark");

    let system = [("theme", "system")];
    let page = browser.submit(&signed_out, "System theme", &system).await;
    assert_eq!(
        (page.address.as_str(), page.theme().as_str()),
        ("/sign-in", "system")
    );
}

#[tokio::test]
async fn visitors_write_nothing_to_disk() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let sizes = || {
        let entries = fs::read_dir(server.data_dir()).unwrap();
        let paths = entries.map(|entry| entry.unwrap().path());
        // SQLite's shared memory is only a file so that processes can share it. Reading changes it.
        let paths = paths.filter(|path| !path.to_str().unwrap().ends_with("-shm"));
        let sizes = paths.map(|path| {
            let metadata = path.metadata().unwrap();
            (path, metadata.len(), metadata.modified().unwrap())
        });
        sizes.collect::<std::collections::BTreeSet<_>>()
    };
    let before = sizes();
    for _ in 0..3 {
        let mut visitor = Browser::new(&server);
        let sign_in = visitor.open("/").await;
        visitor.submit(&sign_in, "Sign in", &[]).await;
    }
    assert_eq!(sizes(), before);
}

/// Every edit and confirmation opens in place, inside the page that it is about, on every page that has them. One that
/// is refused shows the same page again with it open and what was typed, and an edit that is saved leads back to that
/// page, so the person keeps their place.
#[tokio::test]
async fn edits_and_confirmations_open_in_place_and_keep_the_page() {
    let server = TestServer::start().await;
    let pages = all_pages(&server, None).await;
    let (mut browser, _) = sign_in(&server, "amira@example.com").await;
    let mut addresses: Vec<_> = pages
        .iter()
        .filter(|it| it.status == 200 && !it.disclosures().is_empty())
        .map(|it| it.address.split('#').next().unwrap().to_owned())
        .collect();
    addresses.sort();
    addresses.dedup();
    // Too long for any field that it is typed into.
    let typed = "x".repeat(5000);
    let mut tried = BTreeSet::new();
    for address in &addresses {
        let count = browser.open(address).await.disclosures().len();
        for index in 0..count {
            // Afresh each time, as something may have changed.
            let page = browser.open(address).await;
            let mut disclosures = page.disclosures().into_iter();
            let Some(disclosure) = disclosures.nth(index) else {
                continue;
            };
            let Some(form) = disclosure.page.forms().into_iter().next() else {
                continue;
            };
            let tags = form.tags();
            if tags[0].attributes.get("method").map(String::as_str) != Some("post") {
                continue;
            }
            let action = &tags[0].attributes["action"];
            let (as_shown, mistyped, types_text) = fields_of(&tags, &typed);
            if !mistyped.values().any(|it| *it == typed) {
                continue;
            }
            let path = |address: &str| address.split('?').next().unwrap().to_owned();
            tried.insert(path(address));

            let refused = browser.post(action, &mistyped).await;
            let about = format!("{action} on {address}");
            assert_eq!(refused.status, 422, "{about}");
            assert_eq!(refused.title(), page.title(), "{about}");
            let leads_there = |form: &Page| form.tags()[0].attributes.get("action") == Some(action);
            let mut open = refused.disclosures().into_iter().filter(|it| it.is_open);
            let is_open = open.any(|it| it.page.forms().iter().any(leads_there));
            assert!(is_open, "{about}: {}", refused.html);
            assert!(!types_text || refused.html.contains(&typed), "{about}");

            if action.ends_with("/settings") {
                let saved = browser.post(action, &as_shown).await;
                assert_eq!(saved.status, 200, "{about}");
                assert_eq!(path(&saved.address), path(address), "{about}");
            }
        }
    }
    assert!(tried.len() >= 10, "{tried:?}");
}

/// The fields of a form as it is shown, the same with `typed` in each field that takes typing, and whether one of those
/// is not a password, which the page shows again.
fn fields_of(
    tags: &[Tag],
    typed: &str,
) -> (BTreeMap<String, String>, BTreeMap<String, String>, bool) {
    const TYPED: [&str; 6] = ["text", "password", "email", "url", "number", "search"];
    let (mut as_shown, mut mistyped, mut types_text) = (BTreeMap::new(), BTreeMap::new(), false);
    for tag in tags
        .iter()
        .filter(|it| it.name == "input" || it.name == "textarea")
    {
        let Some(name) = tag.attributes.get("name") else {
            continue;
        };
        let kind = tag.attributes.get("type").map_or("text", String::as_str);
        let is_choice = kind == "checkbox" || kind == "radio";
        if is_choice && !tag.attributes.contains_key("checked") {
            continue;
        }
        let value = tag.attributes.get("value").cloned().unwrap_or_default();
        as_shown.insert(name.clone(), value.clone());
        let takes_typing = TYPED.contains(&kind) || tag.name == "textarea";
        types_text |= takes_typing && kind != "password";
        let value = if takes_typing {
            typed.to_owned()
        } else {
            value
        };
        mistyped.insert(name.clone(), value);
    }
    (as_shown, mistyped, types_text)
}
