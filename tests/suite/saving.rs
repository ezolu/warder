//! The searches for Logs that people save for others.

use std::time::Duration;

use crate::support::{
    browser::{Browser, Page},
    people::{PASSWORD, set_up},
    sdk::{Sdk, create_project, log, open_until_it_shows},
    server::TestServer,
};

fn messages(page: &Page) -> Vec<String> {
    page.logs().into_iter().map(|log| log.message).collect()
}

/// Saves the search that `page` shows, and returns the page that follows.
async fn save(browser: &mut Browser, page: &Page, name: &str) -> Page {
    let saved = browser.submit(page, "Save search", &[("name", name)]).await;
    saved.shows(&format!("Saved as <b>{name}</b>"));
    saved
}

#[tokio::test]
async fn a_saved_search_is_there_for_others_and_finds_what_it_found() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    sdk.log(&[log(0.0, "The card was declined"), log(0.0, "Paid by card")])
        .await;
    let list = open_until_it_shows(&mut browser, "/projects/1/logs", "The card was").await;
    assert_eq!(list.logs().len(), 2);
    let fields = [("q", "card NOT paid")];
    let found = browser.submit(&list, "Search", &fields).await;
    save(&mut browser, &found, "Declined").await;

    let stopped = server.stop().await;
    let stopped = stopped.with_member("Vera", "vera@example.com").await;
    let server = stopped.start().await;
    server.clock.advance(Duration::from_secs(60));
    let mut vera = Browser::new(&server);
    let sign_in = vera.open("/sign-in").await;
    let fields = [("email", "vera@example.com"), ("password", PASSWORD)];
    vera.submit(&sign_in, "Sign in", &fields).await;
    let list = vera.open("/projects/1/logs").await;
    let opened = vera.open(&list.link("Declined").unwrap()).await;
    opened.shows("Saved as <b>Declined</b>");
    assert_eq!(messages(&opened), ["The card was declined"]);
    assert_eq!(opened.field("q").attributes["value"], "card NOT paid");
}

#[tokio::test]
async fn a_saved_search_keeps_its_time_and_its_view() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create_project(&mut browser, "Shop").await;
    let dates = "from=2029-12-30T10%3A00&until=2029-12-31T10%3A00";
    for (name, address, opens) in [
        ("Hour", "/logs", "/logs"),
        ("Week", "/logs?q=a&range=7d", "/logs?q=a&range=7d"),
        (
            "What is new",
            "/logs?range=24h&view=patterns&order=newest",
            "/logs?range=24h&view=patterns&order=newest",
        ),
        ("Live", "/logs?q=a&view=stream", "/logs?q=a&view=stream"),
        (
            "Dates",
            &format!("/logs?{dates}"),
            "/logs?from=2029-12-30T10%3A00%3A00Z&until=2029-12-31T10%3A00%3A00Z",
        ),
        // Not which page of it was open.
        (
            "Older",
            "/logs?q=b&at=2029-12-31T00%3A00%3A00Z&before=2029-12-31.1.1",
            "/logs?q=b",
        ),
    ] {
        let page = browser.open(address).await;
        let saved = save(&mut browser, &page, name).await;
        assert_eq!(saved.address, opens, "{name}");
        assert_eq!(saved.link(name).unwrap(), opens);
    }
    // However it is typed.
    let again = browser.open("/logs?q=++a+&range=7d").await;
    again.shows("Saved as <b>Week</b>");
    assert!(!again.html.contains("Saved as <b>Live"));
    let other = browser.open("/logs?q=a&range=24h").await;
    assert!(!other.html.contains("Saved as"));
}

#[tokio::test]
async fn contributors_save_and_delete_searches_and_viewers_only_open_them() {
    let mut server = TestServer::start().await;
    let (owner, _) = set_up(&server).await;
    create_project(&mut owner.clone(), "Shop").await;
    for page in ["/logs", "/projects/1/logs"] {
        let mut browser = owner.on(&server);
        let list = browser.open(&format!("{page}?q=card")).await;
        let saved = save(&mut browser, &list, "Cards").await;

        server = server.stop().await.with_role("viewer").await.start().await;
        let mut browser = owner.on(&server);
        for (form, button) in [(&list, "Save search"), (&saved, "Delete saved search")] {
            let refused = browser.submit(form, button, &[("name", "Mine")]).await;
            assert_eq!(refused.status, 403, "{button}");
        }
        let now = browser.open(page).await;
        assert_eq!(now.link("Mine"), None);
        let opened = browser.open(&now.link("Cards").unwrap()).await;
        opened.shows("Saved as <b>Cards</b>");
        for button in ["Save search", "Delete saved search"] {
            assert!(!opened.offers(button), "{button}");
        }

        for role in ["contributor", "admin", "owner"] {
            server = server.stop().await.with_role(role).await.start().await;
            let mut browser = owner.on(&server);
            let opened = browser.open(&saved.address).await;
            let deleted = browser.submit(&opened, "Delete saved search", &[]).await;
            // The search stays, and can be saved again.
            assert_eq!(deleted.address, saved.address);
            assert_eq!(deleted.link("Cards"), None, "{role}");
            assert!(!deleted.html.contains("Saved as"));
            save(&mut browser, &deleted, "Cards").await;
        }
    }
}

#[tokio::test]
async fn each_project_has_its_own_saved_searches_and_so_do_all_together() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create_project(&mut browser, "Shop").await;
    create_project(&mut browser, "Till").await;
    let pages = ["/logs", "/projects/1/logs", "/projects/2/logs"];
    for page in pages {
        let list = browser.open(page).await;
        assert_eq!(list.link("Everything"), None, "{page}");
        let saved = save(&mut browser, &list, "Everything").await;
        assert_eq!(saved.link("Everything").unwrap(), page);
    }
    // Nor can one be deleted through another page.
    for page in pages {
        let (_, fields) = browser.open(page).await.form("Delete saved search");
        for (number, other) in (1..).zip(pages) {
            if other != page {
                let action = format!("{page}/saved/{number}/delete");
                assert_eq!(browser.post(&action, &fields).await.status, 200);
            }
        }
    }
    for page in pages {
        assert!(browser.open(page).await.link("Everything").is_some());
    }
    let (_, fields) = browser.open("/logs").await.form("Delete saved search");
    let unknown = browser.post("/projects/3/logs/saved", &fields).await;
    assert_eq!(unknown.status, 404);
}

#[tokio::test]
async fn a_search_that_cannot_be_saved_says_why() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let list = browser.open("/logs?q=card&range=24h").await;
    save(&mut browser, &list, "Cards").await;
    for (name, problem) in [
        (" ", "Enter a name."),
        (&*"a".repeat(101), "Use at most 100 characters."),
        (" Cards ", "Another saved search has this name."),
    ] {
        let fields = [("name", name)];
        let refused = browser.submit(&list, "Save search", &fields).await;
        assert_eq!(refused.status, 422, "{name}");
        assert!(refused.html.contains(problem), "{}", refused.html);
        assert_eq!(refused.field("name").attributes["value"], name);
        assert_eq!(refused.field("q").attributes["value"], "card");
    }
    let refused = browser.submit(&list, "Save search", &[]).await;
    let saved = save(&mut browser, &refused, "All cards").await;
    assert_eq!(saved.address, "/logs?q=card&range=24h");

    // It is written with `service.name`, and that no longer fits into an address.
    let long = format!("service:{} ", "a".repeat(2000)).repeat(2);
    let long = format!("{long}{}", "b".repeat(4096 - long.len()));
    let found = browser.submit(&list, "Search", &[("q", &long)]).await;
    assert_eq!(found.status, 200);
    let fields = [("name", "Long")];
    let refused = browser.submit(&found, "Save search", &fields).await;
    assert_eq!(refused.status, 422);
    assert!(
        refused
            .html
            .contains("This search is too long to be saved.")
    );

    // With a mistake there is nothing to save, not even for who sends the form anyway.
    let (action, mut fields) = list.form("Save search");
    fields.insert("name".to_owned(), "Wrong".to_owned());
    for (field, wrong) in [("q", "("), ("from", "never"), ("from", "2029-01-01")] {
        let mut fields = fields.clone();
        fields.insert(field.to_owned(), wrong.to_owned());
        let refused = browser.post(&action, &fields).await;
        assert_eq!(refused.status, 422, "{wrong}");
        assert!(!refused.offers("Save search"));
        assert_eq!(refused.link("Wrong"), None);
    }
}

#[tokio::test]
async fn there_can_be_100_saved_searches() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let list = browser.open("/logs").await;
    for number in 1..=100 {
        save(&mut browser, &list, &format!("Search {number}")).await;
    }
    let fields = [("name", "One more")];
    let refused = browser.submit(&list, "Save search", &fields).await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("There are 100 saved searches here"));
    let deleted = browser.submit(&refused, "Delete saved search", &[]).await;
    save(&mut browser, &deleted, "One more").await;
}

#[tokio::test]
async fn a_saved_search_from_a_date_on_can_be_deleted_once_that_is_too_long_ago() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let list = browser.open("/logs?from=2029-12-31T00%3A00").await;
    let saved = save(&mut browser, &list, "Since the launch").await;
    // For less than a session lasts.
    server.clock.advance(Duration::from_secs(6 * 24 * 60 * 60));
    browser.open(&saved.address).await.shows("Saved as");
    let server = server.stop().await;
    server.clock.advance(Duration::from_secs(30 * 24 * 60 * 60));
    let server = server.start().await;
    let mut browser = Browser::new(&server);
    let sign_in = browser.open("/sign-in").await;
    let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
    browser.submit(&sign_in, "Sign in", &fields).await;
    let opened = browser.open(&saved.address).await;
    assert_eq!(opened.status, 422);
    assert!(opened.html.contains("This is more than 31 days"));
    let deleted = browser.submit(&opened, "Delete saved search", &[]).await;
    assert_eq!(deleted.link("Since the launch"), None);
}
