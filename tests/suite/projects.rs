//! Projects, their DSNs and the keys in them.

use std::time::Duration;

use crate::support::{
    browser::Page,
    people::set_up,
    sdk::{create_project as create, dsn},
    server::TestServer,
};

/// The key in the DSN that the settings show.
#[track_caller]
fn key(settings: &Page) -> String {
    let dsn = dsn(settings).expect("there is a DSN");
    let (_, rest) = dsn.split_once("://").unwrap();
    rest.split_once('@').unwrap().0.to_owned()
}

/// Each key in the list, with whether it is marked as revoked.
fn keys(settings: &Page) -> Vec<(String, bool)> {
    let rows = settings.html.split("<li class=\"key\">").skip(1);
    rows.map(|row| {
        let row = row.split("</li>").next().unwrap();
        let (_, key) = row.split_once("<code>").unwrap();
        let revoked = row.contains(">Revoked<");
        assert_ne!(revoked, row.contains(">Active<"));
        (key.split_once('<').unwrap().0.to_owned(), revoked)
    })
    .collect()
}

#[tokio::test]
async fn the_empty_dashboard_leads_to_the_first_project_and_its_dsn() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    dashboard.shows("Create your first Project");

    let fields = [("name", "  Checkout <api> ")];
    let settings = browser.submit(&dashboard, "Create Project", &fields).await;

    assert_eq!(settings.address, "/projects/1/settings");
    settings.shows("<h1>Checkout &#60;api&#62; settings</h1>");
    let key = key(&settings);
    assert!(key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let host = server.address();
    assert_eq!(dsn(&settings).unwrap(), format!("http://{key}@{host}/1"));
    let dashboard = browser.open("/").await;
    assert!(!dashboard.offers("Create Project"));
}

#[tokio::test]
async fn projects_are_listed_on_their_page_and_in_the_switcher_by_their_current_name() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create(&mut browser, "worker").await;
    let settings = create(&mut browser, "Storefront").await;

    let fields = [("name", "Accounts")];
    let settings = browser.submit(&settings, "Save name", &fields).await;
    assert_eq!(settings.address, "/projects/2/settings");
    settings.shows("<h1>Accounts settings</h1>");

    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let projects = browser.open("/projects").await;
    let settings = browser.open("/projects/1/settings").await;
    // The list leads to the Issues of each, and the switcher to the page that is open.
    for (page, leads_to) in [(projects, "issues"), (settings, "settings")] {
        assert!(!page.html.contains("Storefront"));
        let position = |project: u8| {
            let link = format!("href=\"/projects/{project}/{leads_to}\"");
            page.html.find(&link).unwrap()
        };
        assert!(position(2) < position(1));
        page.shows("Accounts");
        page.shows("worker");
    }
}

#[tokio::test]
async fn a_project_needs_a_name() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    let settings = create(&mut browser, "Checkout").await;
    let long = "a".repeat(101);
    for (name, problem) in [
        (" ", "Enter a name."),
        (long.as_str(), "Use at most 100 characters."),
        ("a\nb", "Use only ordinary characters."),
    ] {
        for (page, button) in [(&dashboard, "Create Project"), (&settings, "Save name")] {
            let refused = browser.submit(page, button, &[("name", name)]).await;
            assert_eq!(refused.status, 422);
            assert!(refused.html.contains(problem), "{button}: {problem}");
            assert_eq!(refused.field("name").attributes["value"], name);
            assert!(refused.offers(button));
        }
    }
    let settings = browser.open("/projects/1/settings").await;
    settings.shows("<h1>Checkout settings</h1>");
    assert_eq!(browser.open("/projects/2/settings").await.status, 404);
}

#[tokio::test]
async fn the_settings_have_a_snippet_with_the_dsn_for_each_language() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create(&mut browser, "Checkout").await;
    let dsn = dsn(&settings).unwrap();
    for (language, starts_the_sdk) in [
        ("JavaScript", "Sentry.init({"),
        ("Python", "sentry_sdk.init("),
        ("PHP", "\\Sentry\\init(["),
        ("Ruby", "Sentry.init do |config|"),
        ("Rust", "sentry::init("),
        ("Java", "Sentry.init(options ->"),
        (".NET", "SentrySdk.Init(options =>"),
        ("Go", "sentry.Init(sentry.ClientOptions{"),
    ] {
        settings.shows(&format!("{language}</label>"));
        let has_it = |code: &String| code.contains(starts_the_sdk) && code.contains(&dsn);
        assert!(settings.code().iter().any(has_it), "{language}");
    }
}

#[tokio::test]
async fn a_dsn_follows_the_base_url_and_its_path() {
    for (base_url, before, after) in [
        ("https://example.com", "https://", "@example.com/1"),
        (
            "https://example.com:8443/tools/warder/",
            "https://",
            "@example.com:8443/tools/warder/1",
        ),
        ("http://[::1]:3000/w", "http://", "@[::1]:3000/w/1"),
    ] {
        let server = TestServer::start_at(base_url).await;
        let (mut browser, dashboard) = set_up(&server).await;
        let fields = [("name", "Checkout")];
        let settings = browser.submit(&dashboard, "Create Project", &fields).await;
        let key = key(&settings);
        assert_eq!(dsn(&settings).unwrap(), format!("{before}{key}{after}"));
    }
}

#[tokio::test]
async fn a_rotated_key_is_replaced_and_stays_listed_as_revoked() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let before = create(&mut browser, "Checkout").await;
    let first = key(&before);
    assert_eq!(keys(&before), [(first.clone(), false)]);

    server.clock.advance(Duration::from_secs(36 * 60 * 60));
    let after = browser.submit(&before, "Rotate key", &[]).await;

    assert_eq!(after.address, "/projects/1/settings");
    let second = key(&after);
    assert_ne!(first, second);
    let expected = [(second, false), (first, true)];
    assert_eq!(keys(&after), expected);
    after.shows("Created 1 Jan 2030, 00:00 UTC. Revoked 2 Jan 2030, 12:00 UTC.");

    // A page that was open since before cannot revoke the new key by accident.
    let late = browser.submit(&before, "Rotate key", &[]).await;
    assert_eq!(keys(&late), expected);
    let server = server.stop().await.start().await;
    let settings = browser.on(&server).open("/projects/1/settings").await;
    assert_eq!(keys(&settings), expected);
}

#[tokio::test]
async fn a_project_whose_key_was_revoked_has_no_dsn_until_it_gets_a_new_key() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let other = create(&mut browser, "Storefront").await;
    let before = create(&mut browser, "Checkout").await;
    let first = key(&before);

    let without = browser.submit(&before, "Revoke key", &[]).await;
    without.shows("No active key");
    assert_eq!(dsn(&without), None);
    assert_eq!(keys(&without), [(first.clone(), true)]);
    // Rotating it on a page that is still open does not undo that.
    let late = browser.submit(&before, "Rotate key", &[]).await;
    assert_eq!(keys(&late), [(first.clone(), true)]);

    let after = browser.submit(&without, "Create key", &[]).await;
    let expected = [(key(&after), false), (first, true)];
    assert_eq!(keys(&after), expected);
    // Pressed twice, it makes one key.
    let again = browser.submit(&without, "Create key", &[]).await;
    assert_eq!(keys(&again), expected);

    let settings = browser.open("/projects/1/settings").await;
    assert_eq!(keys(&settings), keys(&other));
}

#[tokio::test]
async fn a_key_is_changed_only_through_its_own_project() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = create(&mut browser, "Checkout").await;
    let storefront = create(&mut browser, "Storefront").await;
    for button in ["Rotate key", "Revoke key"] {
        let (action, fields) = checkout.form(button);
        let wrong = action.replace("/projects/1/", "/projects/2/");
        assert_ne!(action, wrong);
        browser.post(&wrong, &fields).await;
    }
    for (address, before) in [("1", checkout), ("2", storefront)] {
        let address = format!("/projects/{address}/settings");
        assert_eq!(keys(&browser.open(&address).await), keys(&before));
    }
    for nothing in ["0", "3", "-1", "x", "99999999999999999999"] {
        let address = format!("/projects/{nothing}/settings");
        assert_eq!(browser.open(&address).await.status, 404, "{address}");
    }
}

#[tokio::test]
async fn a_project_has_no_rate_limit_until_one_is_set_and_none_once_it_is_emptied() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create(&mut browser, "Checkout").await;
    let settings = create(&mut browser, "Storefront").await;
    let limit = |page: &Page| page.field("rate_limit").attributes["value"].clone();
    assert_eq!(limit(&settings), "");

    for (typed, kept) in [(" 250 ", "250"), ("1", "1"), ("1000000", "1000000")] {
        let fields = [("rate_limit", typed)];
        let saved = browser.submit(&settings, "Save limit", &fields).await;
        assert_eq!(saved.address, "/projects/2/settings");
        assert_eq!(limit(&saved), kept);
    }
    for wrong in ["0", "-1", "1.5", "1000001", "many", "99999999999999999999"] {
        let fields = [("rate_limit", wrong)];
        let refused = browser.submit(&settings, "Save limit", &fields).await;
        assert_eq!(refused.status, 422, "{wrong}");
        let problem = "Enter a whole number from 1 to 1,000,000, or nothing for no limit.";
        assert!(refused.html.contains(problem), "{wrong}");
        assert_eq!(limit(&refused), wrong);
        assert_eq!(refused.field("name").attributes["value"], "Storefront");
    }

    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let settings = browser.open("/projects/2/settings").await;
    assert_eq!(limit(&settings), "1000000");
    let other = browser.open("/projects/1/settings").await;
    assert_eq!(limit(&other), "");
    let fields = [("rate_limit", " ")];
    let without = browser.submit(&settings, "Save limit", &fields).await;
    assert_eq!(limit(&without), "");
}

#[tokio::test]
async fn only_owners_and_admins_create_and_change_projects() {
    // The DSN must outlive the restarts, which change the port.
    let mut server = TestServer::start_at("http://example.com").await;
    let (mut browser, dashboard) = set_up(&server).await;
    let settings = create(&mut browser, "Checkout").await;
    let without_key = {
        let other = create(&mut browser, "Storefront").await;
        browser.submit(&other, "Revoke key", &[]).await
    };
    let actions = [
        (&dashboard, "Create Project"),
        (&settings, "Save name"),
        (&settings, "Save limit"),
        (&settings, "Rotate key"),
        (&settings, "Revoke key"),
        (&without_key, "Create key"),
    ];

    for role in ["viewer", "contributor"] {
        server = server.stop().await.with_role(role).await.start().await;
        let mut browser = browser.on(&server);
        for (page, button) in actions {
            let fields = [("name", "Changed"), ("rate_limit", "5")];
            let refused = browser.submit(page, button, &fields).await;
            assert_eq!(refused.status, 403, "{role}: {button}");
        }
        // They read the rest, and are offered nothing that would be refused.
        let projects = browser.open("/projects").await;
        projects.shows("Checkout");
        assert!(!projects.html.contains("Changed"));
        let now = browser.open("/projects/1/settings").await;
        let shown = now.code();
        assert!(dsn(&settings).is_some_and(|dsn| shown.contains(&dsn)));
        now.shows("<p><b>No limit</b></p>");
        let other = browser.open("/projects/2/settings").await;
        other.shows("No active key");
        for (_, button) in actions {
            for page in [&projects, &now, &other] {
                assert!(!page.offers(button), "{role}: {button}");
            }
        }
    }

    server = server.stop().await.with_role("admin").await.start().await;
    let mut browser = browser.on(&server);
    let now = browser.open("/projects/1/settings").await;
    assert_eq!(keys(&now), keys(&settings));
    for (page, button) in actions {
        let fields = [("name", "Changed")];
        let page = browser.submit(page, button, &fields).await;
        assert_eq!(page.status, 200, "admin: {button}");
    }
}

#[tokio::test]
async fn without_a_project_others_learn_who_can_create_one() {
    let server = TestServer::start().await;
    let (browser, _) = set_up(&server).await;
    let stopped = server.stop().await.with_role("viewer").await;
    let server = stopped.start().await;
    let mut browser = browser.on(&server);
    for address in ["/", "/projects"] {
        let page = browser.open(address).await;
        page.shows("An Owner or Admin creates the first one.");
        assert!(!page.offers("Create Project"));
    }
}
