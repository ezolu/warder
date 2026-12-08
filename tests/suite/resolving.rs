//! Resolving Issues, the Regressions that reopen them, and the history of each.

use serde_json::json;

use crate::support::{
    browser::{Browser, Page},
    people::{PASSWORD, set_up},
    sdk::{Sdk, create_project, event_id, until_processed},
    server::TestServer,
};

const ISSUE: &str = "/projects/1/issues/1";

/// One Project with its SDK. Each Event and each marker that it sends gets another id.
struct Shop {
    server: TestServer,
    browser: Browser,
    sdk: Sdk,
    sent: usize,
}

impl Shop {
    async fn open() -> Self {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        Self {
            server,
            browser,
            sdk,
            sent: 0,
        }
    }

    /// Sends an Event of the Issue called `title`, from `release` unless that is empty.
    async fn send(&mut self, title: &str, release: &str) {
        self.sent += 1;
        let mut event = json!({ "message": title, "fingerprint": [title] });
        if !release.is_empty() {
            event["release"] = release.into();
        }
        self.sdk.capture(&event_id(self.sent), &event).await;
    }

    /// The page at `address`, once all that was sent is processed.
    async fn see(&mut self, address: &str) -> Page {
        self.sent += 1;
        until_processed(&mut self.browser, &self.sdk, self.sent).await;
        self.browser.open(address).await
    }

    /// Presses `button` on the page of the first Issue.
    async fn press(&mut self, button: &str) -> Page {
        let issue = self.see(ISSUE).await;
        let pressed = self.browser.submit(&issue, button, &[]).await;
        assert_eq!((pressed.status, pressed.address.as_str()), (200, ISSUE));
        pressed
    }
}

/// What has become of an Issue, as its page says.
fn state(page: &Page) -> String {
    let (_, state) = page.html.split_once("class=\"issue-state\">").unwrap();
    state.split('<').next().unwrap().to_owned()
}

/// What happened to an Issue, the last first: "Resolved by Amira Khan".
fn history(page: &Page) -> Vec<String> {
    let (_, history) = page.html.split_once(">History</h2>").unwrap();
    let history = history.split("</section>").next().unwrap();
    let rows = history.split("<li>").skip(1);
    rows.map(|row| {
        let (what, _) = row.split_once("</p>").unwrap();
        what.replace("<p>", "")
            .replace("<b>", "")
            .replace("</b>", "")
    })
    .map(|row| row.trim().to_owned())
    .collect()
}

#[tokio::test]
async fn an_event_at_or_after_the_fix_reopens_the_issue_and_an_older_one_does_not() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.9.0").await;
    shop.send("Another", "1.10.0").await;
    let issue = shop.see(ISSUE).await;
    assert_eq!(state(&issue), "Open");
    assert_eq!(history(&issue), ["New Issue"]);

    // The highest Release that is known, also if this Issue never came from it.
    let resolved = shop.press("Resolve now").await;
    assert_eq!(state(&resolved), "Resolved");
    resolved.shows("from Release 1.10.0 or a later one");
    assert_eq!(history(&resolved), ["Resolved by Amira Khan", "New Issue"]);

    for older in ["1.9.0", "", "1.10.0-rc.1", "0.1.0"] {
        shop.send("It broke", older).await;
        assert_eq!(state(&shop.see(ISSUE).await), "Resolved", "{older:?}");
    }
    for at_or_after in ["1.10.0", "1.10.1"] {
        shop.send("It broke", at_or_after).await;
        // Those that follow change nothing.
        shop.send("It broke", at_or_after).await;
        let issue = shop.see(ISSUE).await;
        assert_eq!(state(&issue), "Open", "{at_or_after}");
        assert_eq!(
            history(&issue)[..2],
            ["Regression", "Resolved by Amira Khan"]
        );
        let said = issue.section("History").unwrap();
        assert!(
            said.contains(&format!("From Release {at_or_after}")),
            "{said}"
        );
        shop.press("Resolve now").await;
    }
}

/// The Releases that someone can choose from, each with the value of its option.
fn releases(page: &Page) -> Vec<(String, String)> {
    let options = page.html.split("<option value=\"").skip(1);
    let options = options.filter_map(|option| option.split_once("</option>")?.0.split_once('>'));
    options
        .map(|(value, name)| (value.split('"').next().unwrap(), name))
        .filter(|(_, name)| !name.is_empty())
        .map(|(value, name)| (value.to_owned(), name.to_owned()))
        .collect()
}

fn names(page: &Page) -> Vec<String> {
    releases(page).into_iter().map(|(_, name)| name).collect()
}

#[tokio::test]
async fn releases_have_an_order_that_never_changes() {
    let mut shop = Shop::open().await;
    let long = "9".repeat(30);
    // As they are seen first, in epochs of SemVer and other names, and from the top as they are ordered then.
    let epochs: [(&[&str], &[&str]); 4] = [
        (
            &[
                "1.0.0",
                "1.0.0-alpha",
                "1.0.0-alpha.beta",
                "1.0.0-alpha.1",
                "1.0.0-2",
                "1.0.0-11",
                "1.0.0-rc-1",
                "1.0.0-rc",
                "1.0.0-beta.11",
                "1.0.0-beta.2",
                "0.9.10",
                "0.10.0",
                &format!("1.{long}.0"),
                "1.10.0",
                "1.9.0",
                "1.0.0+b.01",
                "1.0.0+a",
                "1.0.0--",
            ],
            &[
                &format!("1.{long}.0"),
                "1.10.0",
                "1.9.0",
                "1.0.0+a",
                "1.0.0+b.01",
                "1.0.0",
                "1.0.0-rc-1",
                "1.0.0-rc",
                "1.0.0-beta.11",
                "1.0.0-beta.2",
                "1.0.0-alpha.beta",
                "1.0.0-alpha.1",
                "1.0.0-alpha",
                "1.0.0--",
                "1.0.0-11",
                "1.0.0-2",
                "0.10.0",
                "0.9.10",
            ],
        ),
        // None of these is exactly a SemVer.
        (
            &[
                "v9.0.0",
                "shop@1.0.0",
                "1.0",
                "01.0.0",
                "1.0.0-01",
                "1.0.0-",
                "1.0.0+",
                "1.0.0-a..b",
                "1.0.0.0",
                "1.0.0 ",
                "1.0.0-é",
                "+1.0.0",
                "a1b2c3",
            ],
            &[
                "a1b2c3",
                "+1.0.0",
                "1.0.0-é",
                "1.0.0 ",
                "1.0.0.0",
                "1.0.0-a..b",
                "1.0.0+",
                "1.0.0-",
                "1.0.0-01",
                "01.0.0",
                "1.0",
                "shop@1.0.0",
                "v9.0.0",
            ],
        ),
        (&["0.0.2", "0.0.1"], &["0.0.2", "0.0.1"]),
        (&["red", "blue"], &["blue", "red"]),
    ];
    let mut expected: Vec<String> = Vec::new();
    for (seen, ordered) in epochs {
        for name in seen {
            shop.send("It broke", name).await;
        }
        // Those that are known stay where they are, and start no epoch.
        shop.send("It broke", "1.0.0").await;
        shop.send("It broke", "v9.0.0").await;
        if expected.is_empty() {
            // This is the first time that the latter is seen.
            expected.push("v9.0.0".to_owned());
            expected.extend(ordered.iter().map(|&name| name.to_owned()));
        } else {
            let first = ordered.iter().filter(|name| **name != "v9.0.0");
            expected.splice(..0, first.map(|&name| name.to_owned()));
        }
        assert_eq!(names(&shop.see(ISSUE).await), expected);
    }
    // The filter of a list offers them in the same order.
    let list = shop.browser.open("/projects/1/issues").await;
    let (_, offers) = list.html.split_once("id=\"release-offers\">").unwrap();
    let offers = offers.split("</datalist>").next().unwrap();
    let offers: Vec<_> = offers
        .split("value=\"")
        .skip(1)
        .map(|it| it.split('"').next().unwrap().replace("&#43;", "+"))
        .collect();
    assert_eq!(offers, expected);
}

#[tokio::test]
async fn an_issue_resolved_in_the_next_release_stays_open_until_a_newer_one_is_seen() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    shop.send("It broke", "2.0.0").await;
    let waiting = shop.press("Resolve in next Release").await;
    let set = "Set to be resolved in the next Release by Amira Khan";
    assert_eq!(history(&waiting), [set, "New Issue"]);
    for button in ["Resolve now", "Resolve in next Release"] {
        assert!(!waiting.offers(button), "{button}");
    }
    for older in ["1.0.0", "2.0.0", "", "1.5.0", "2.0.0-rc.1"] {
        shop.send("It broke", older).await;
        shop.send("Another", older).await;
        let issue = shop.see(ISSUE).await;
        assert_eq!(state(&issue), "Open", "{older:?}");
        issue.shows("It will be resolved when an Event comes from a newer Release.");
    }
    let list = shop.browser.open("/issues").await;
    list.shows("Awaits the next Release");

    // Whatever Issue it is that comes from there.
    shop.send("Another", "2.0.1").await;
    let resolved = shop.see(ISSUE).await;
    assert_eq!(state(&resolved), "Resolved");
    assert_eq!(history(&resolved), ["Resolved", set, "New Issue"]);
    let said = resolved.section("History").unwrap();
    assert!(said.contains("Release 2.0.1 was the next one"), "{said}");
    shop.send("It broke", "2.0.0").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Resolved");
    shop.send("It broke", "2.0.1").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");

    // If the Issue itself comes from the next Release, that was no fix.
    shop.press("Resolve in next Release").await;
    shop.send("It broke", "3.0.0").await;
    let issue = shop.see(ISSUE).await;
    assert_eq!(state(&issue), "Open");
    assert_eq!(history(&issue)[..3], ["Regression", "Resolved", set]);
    assert!(issue.offers("Resolve in next Release"));

    // Opened again, it does not wait any more.
    shop.press("Resolve in next Release").await;
    let opened = shop.press("Open again").await;
    assert_eq!(history(&opened)[..2], ["Opened again by Amira Khan", set]);
    shop.send("Another", "4.0.0").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

#[tokio::test]
async fn without_a_known_release_the_next_event_reopens_an_issue() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let resolved = shop.press("Resolve now").await;
    resolved.shows("The next Event will reopen it.");
    assert!(!resolved.offers("Resolve in this Release"));
    // That of another Issue does not.
    shop.send("Another", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Resolved");
    shop.send("It broke", "").await;
    let issue = shop.see(ISSUE).await;
    assert_eq!(state(&issue), "Open");
    assert_eq!(history(&issue)[0], "Regression");

    // The first Release that is ever seen is the next one.
    shop.press("Resolve in next Release").await;
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
    shop.send("Another", "red").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Resolved");
}

#[tokio::test]
async fn the_release_with_the_fix_can_be_chosen() {
    let mut shop = Shop::open().await;
    for release in ["1.0.0", "2.0.0", "3.0.0"] {
        shop.send("It broke", release).await;
    }
    let issue = shop.see(ISSUE).await;
    let known = releases(&issue);
    let fix = [("fixed_in", known[1].0.as_str())];
    let button = "Resolve in this Release";
    let resolved = shop.browser.submit(&issue, button, &fix).await;
    assert_eq!(state(&resolved), "Resolved");
    resolved.shows("from Release 2.0.0 or a later one");
    let said = resolved.section("History").unwrap();
    assert!(said.contains("Fixed in Release 2.0.0"), "{said}");
    shop.send("It broke", "1.0.0").await;
    let resolved = shop.see(ISSUE).await;
    assert_eq!(state(&resolved), "Resolved");

    // It was a later one after all.
    let fix = [("fixed_in", known[0].0.as_str())];
    shop.browser.submit(&resolved, button, &fix).await;
    shop.send("It broke", "2.0.0").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Resolved");
    shop.send("It broke", "3.0.0").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");

    // That of another Project is none to choose.
    let till = Sdk::new(&create_project(&mut shop.browser, "Till").await);
    let event = json!({ "message": "Jammed", "release": "9.0.0" });
    till.capture(&event_id(1), &event).await;
    until_processed(&mut shop.browser, &till, 2).await;
    let of_till = shop.browser.open("/projects/2/issues/1").await;
    assert_eq!(of_till.status, 404);
    let list = shop.browser.open("/projects/2/issues?q=jammed").await;
    let jammed = shop.browser.open(&list.issues()[0].link).await;
    let other = releases(&jammed).remove(0);
    assert_eq!(other.1, "9.0.0");
    let fix = [("fixed_in", other.0.as_str())];
    let issue = shop.see(ISSUE).await;
    let refused = shop.browser.submit(&issue, button, &fix).await;
    assert_eq!(refused.status, 404);
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

#[tokio::test]
async fn whoever_acts_on_an_issue_that_has_changed_is_told_so() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    let seen = shop.see(ISSUE).await;
    let preview = shop.browser.open("/issues?q=broke&preview=1").await;
    // More Events are no change to it.
    shop.send("It broke", "1.0.0").await;
    shop.see(ISSUE).await;
    shop.browser.submit(&seen, "Resolve now", &[]).await;
    let resolved = shop.see(ISSUE).await;
    assert_eq!(state(&resolved), "Resolved");

    let told = "<b>This Issue changed while you were looking at it</b>, so nothing was done.";
    for button in ["Resolve now", "Resolve in next Release"] {
        for page in [&seen, &preview] {
            let refused = shop.browser.submit(page, button, &[]).await;
            assert_eq!(refused.status, 409);
            assert!(refused.html.contains(told), "{}", refused.html);
            // It is shown as it is now, and can be changed from there.
            assert!(refused.html.contains("from Release 1.0.0 or a later one"));
            assert!(refused.offers("Open again") && !refused.offers("Resolve now"));
        }
    }
    let refused = shop.browser.submit(&preview, "Resolve now", &[]).await;
    assert_eq!(refused.field("q").attributes["value"], "broke");
    let now = shop.see(ISSUE).await;
    assert!(!now.html.contains(told));
    assert_eq!(history(&now), history(&resolved));

    // So is whoever did not see that it came back.
    shop.send("It broke", "1.0.0").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
    let refused = shop.browser.submit(&resolved, "Open again", &[]).await;
    assert_eq!(refused.status, 409);
    let retried = shop.browser.submit(&refused, "Resolve now", &[]).await;
    assert_eq!(state(&retried), "Resolved");
}

#[tokio::test]
async fn an_action_that_changes_nothing_is_skipped() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    shop.send("It broke", "2.0.0").await;
    let open = shop.see(ISSUE).await;
    assert!(!open.offers("Open again"));
    let highest = releases(&open)[0].0.clone();
    let chosen = ("fixed_in", highest.as_str());
    let resolve = [("action", "resolve")];
    let in_next = [("action", "resolve_in_next")];
    let in_chosen = [("action", "resolve_in"), chosen];
    for (first, again) in [
        (&[("action", "open")][..], &[&[("action", "open")][..]][..]),
        (&resolve, &[&resolve, &in_chosen]),
        (&in_chosen, &[&resolve, &in_chosen]),
        (&in_next, &[&resolve, &in_next]),
    ] {
        // Back to the start. Any form will do, as it says what to do in a field.
        let button = "Resolve in this Release";
        let page = shop.see(ISSUE).await;
        let open = [("action", "open")];
        let page = shop.browser.submit(&page, button, &open).await;
        let done = shop.browser.submit(&page, button, first).await;
        for again in again {
            let page = shop.browser.submit(&done, button, again).await;
            assert_eq!(page.status, 200, "{first:?}, {again:?}");
            assert_eq!(history(&page), history(&done), "{first:?}, {again:?}");
            assert_eq!(state(&page), state(&done));
        }
        // It is no change for others, either.
        let button = "Resolve in this Release";
        let changed = shop.browser.submit(&done, button, &in_next).await;
        assert_eq!(changed.status, 200, "{first:?}");
    }
    let page = shop.see(ISSUE).await;
    for wrong in [
        &[("action", "close")][..],
        &[("revision", "")],
        &[("action", "resolve_in"), ("fixed_in", "x")],
        &[("list", "x")],
        &[("event", "x")],
        &[("frames", "x")],
    ] {
        let button = "Resolve in this Release";
        let refused = shop.browser.submit(&page, button, wrong).await;
        assert_eq!(refused.status, 404, "{wrong:?}");
    }
}

#[tokio::test]
async fn an_event_that_is_sent_again_is_no_second_regression() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    let event = json!({ "message": "It broke", "fingerprint": ["It broke"], "release": "1.0.0" });
    shop.press("Resolve now").await;
    // Those of before say nothing new.
    shop.sdk.capture(&event_id(1), &event).await;
    assert_eq!(state(&shop.see(ISSUE).await), "Resolved");

    for _ in 0..3 {
        shop.sdk.capture(&event_id(500), &event).await;
    }
    let expected = ["Regression", "Resolved by Amira Khan", "New Issue"];
    assert_eq!(history(&shop.see(ISSUE).await), expected);
    shop.press("Resolve now").await;
    shop.sdk.capture(&event_id(500), &event).await;
    let issue = shop.see(ISSUE).await;
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue)[1..], expected);
}

#[tokio::test]
async fn the_history_names_who_acted_also_when_they_have_left() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.see(ISSUE).await;
    let vera = "vera@example.com";
    let stopped = shop.server.stop().await.with_member("Vera <3", vera).await;
    let server = stopped.with_role("contributor").await.start().await;
    let mut browser = Browser::new(&server);
    let sign_in = browser.open("/sign-in").await;
    let fields = [("email", vera), ("password", PASSWORD)];
    browser.submit(&sign_in, "Sign in", &fields).await;
    let issue = browser.open(ISSUE).await;
    let resolved = browser.submit(&issue, "Resolve now", &[]).await;
    assert_eq!(history(&resolved)[0], "Resolved by Vera &#60;3");
    let mut amira = shop.browser.on(&server);
    let issue = amira.open(ISSUE).await;
    amira.submit(&issue, "Open again", &[]).await;

    let stopped = server.stop().await;
    let stopped = stopped.with_name("amira@example.com", "Amira Noor").await;
    let server = stopped.without_member(vera).await.start().await;
    // Nobody else gets the place of the one who left.
    let stopped = server.stop().await.with_member("Vic", "vic@example.com");
    let server = stopped.await.start().await;
    let issue = shop.browser.on(&server).open(ISSUE).await;
    let expected = [
        "Opened again by Amira Noor",
        "Resolved by Vera &#60;3 (former Member)",
        "New Issue",
    ];
    assert_eq!(history(&issue), expected);
}

#[tokio::test]
async fn contributors_and_above_can_act_and_viewers_cannot() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    let page = shop.see(ISSUE).await;
    let Shop {
        mut server,
        browser: owner,
        ..
    } = shop;
    let buttons = [
        "Resolve now",
        "Resolve in next Release",
        "Resolve in this Release",
    ];
    server = server.stop().await.with_role("viewer").await.start().await;
    let mut browser = owner.on(&server);
    for button in buttons {
        let refused = browser.submit(&page, button, &[]).await;
        assert_eq!(refused.status, 403, "{button}");
    }
    for address in [ISSUE, "/issues?preview=1"] {
        let page = browser.open(address).await;
        page.shows("It broke");
        for button in buttons.iter().chain(&["Open again"]) {
            assert!(!page.offers(button), "{button}");
        }
    }
    assert_eq!(history(&browser.open(ISSUE).await), ["New Issue"]);

    for role in ["contributor", "admin", "owner"] {
        server = server.stop().await.with_role(role).await.start().await;
        let mut browser = owner.on(&server);
        let page = browser.open(ISSUE).await;
        let page = browser.submit(&page, "Resolve now", &[]).await;
        assert_eq!(state(&page), "Resolved", "{role}");
        let page = browser.submit(&page, "Open again", &[]).await;
        assert_eq!(state(&page), "Open", "{role}");
    }
}

#[tokio::test]
async fn a_preview_offers_the_same_and_leads_back_to_its_list() {
    let mut shop = Shop::open().await;
    for title in ["Card one", "Card two", "Card three"] {
        shop.send(title, "1.0.0").await;
    }
    shop.see(ISSUE).await;
    for list in ["/issues", "/projects/1/issues"] {
        let address = format!("{list}?q=card&release=1.0.0&preview=2");
        let page = shop.browser.open(&address).await;
        assert_eq!(page.issues().len(), 3);
        let chosen = [("fixed_in", releases(&page).last().unwrap().0.clone())];
        let chosen = chosen.each_ref().map(|(name, id)| (*name, id.as_str()));
        for button in [
            "Resolve now",
            "Resolve in next Release",
            "Resolve in this Release",
        ] {
            let page = shop.browser.open(&address).await;
            let done = shop.browser.submit(&page, button, &chosen).await;
            assert_eq!(
                (done.status, done.address),
                (200, format!("{address}#issue-2"))
            );
            // It is gone from those that are open, unless it waits, but can still be opened again.
            let is_listed = done.html.contains("id=\"issue-2\"");
            assert_eq!(is_listed, button == "Resolve in next Release", "{button}");
            let opened = shop.browser.open(&address).await;
            let opened = shop.browser.submit(&opened, "Open again", &[]).await;
            assert_eq!(opened.issues().len(), 3);
        }
    }
    // On the page of an Event, one stays there.
    let event = format!("{ISSUE}/events/{}", event_id(1));
    let own = format!("{event}?frames=own");
    let page = shop.browser.open(&own).await;
    let done = shop.browser.submit(&page, "Resolve now", &[]).await;
    assert_eq!((done.status, done.address.as_str()), (200, own.as_str()));
    let refused = shop.browser.submit(&page, "Resolve now", &[]).await;
    assert_eq!(refused.status, 409);
    assert!(!refused.html.contains("Latest Event</h2>"));
}

#[tokio::test]
async fn a_long_history_has_several_pages_and_leads_to_the_events() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let mut page = shop.see(ISSUE).await;
    for _ in 0..30 {
        page = shop.browser.submit(&page, "Resolve now", &[]).await;
        page = shop.browser.submit(&page, "Open again", &[]).await;
    }
    shop.browser.submit(&page, "Resolve now", &[]).await;
    shop.send("It broke", "").await;
    let page = shop.see(ISSUE).await;
    let latest = history(&page);
    assert_eq!((latest.len(), &latest[0][..]), (50, "Regression"));
    let event = format!("{ISSUE}/events/{}", event_id(3));
    assert_eq!(page.link("Its Event").unwrap(), event);
    assert_eq!(page.link("Latest history"), None);
    let older = shop
        .browser
        .open(&page.link("Older history").unwrap())
        .await;
    let earlier = history(&older);
    assert_eq!((earlier.len(), &earlier[12][..]), (13, "New Issue"));
    assert_eq!(earlier[0], "Opened again by Amira Khan");
    assert_eq!(older.link("Older history"), None);
    let again = shop
        .browser
        .open(&older.link("Latest history").unwrap())
        .await;
    assert_eq!(history(&again), latest);
    assert_eq!(
        shop.browser.open(&format!("{ISSUE}?before=x")).await.status,
        404
    );
}
