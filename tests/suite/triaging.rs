//! What helps people to decide about an Issue: how its Events divide over the values of each Tag, and the preview
//! beside the list.

use serde_json::{Value, json};

use crate::support::{
    browser::Page,
    people::set_up,
    sdk::{Sdk, create_project, event_id, until_processed},
    server::TestServer,
};

/// So many minutes before the server's start, which is when nothing else says it.
fn minutes_ago(minutes: usize) -> i64 {
    1_893_456_000 - 60 * minutes as i64
}

const ISSUE: &str = "/projects/1/issues/1";

/// An Event of the Issue "It broke" with these Tags.
fn tagged(tags: Value) -> Value {
    json!({ "message": "It broke", "tags": tags })
}

fn titles(page: &Page) -> Vec<String> {
    page.issues().into_iter().map(|issue| issue.title).collect()
}

#[tokio::test]
async fn an_issue_shows_how_its_events_divide_over_the_values_of_each_tag() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let mut events = [
        tagged(json!({ "region": "eu", "a \"key\"": "c:\\temp \"x\"" })),
        tagged(json!({ "region": "us" })),
        tagged(json!({ "region": "eu", "plan": "" })),
        tagged(json!({ "region": "eu" })),
        tagged(json!({ "plan": "pro" })),
    ];
    events[0]["environment"] = "production".into();
    events[0]["release"] = "shop@1".into();
    for (number, event) in events.iter().enumerate() {
        sdk.capture(&event_id(number), event).await;
        // Sent again, it is still the same one.
        sdk.capture(&event_id(number), event).await;
    }
    let other = json!({ "message": "Another Issue", "tags": { "region": "eu" } });
    sdk.capture(&event_id(10), &other).await;
    until_processed(&mut browser, &sdk, 100).await;

    let issue = browser.open(ISSUE).await;
    for (key, expected) in [
        (
            "region",
            &["eu 3 · 60%", "us 1 · 20%", "Without it 1 · 20%"][..],
        ),
        ("environment", &["production 1 · 20%", "Without it 4 · 80%"]),
        ("release", &["shop@1 1 · 20%", "Without it 4 · 80%"]),
        (
            "plan",
            &["(empty) 1 · 20%", "pro 1 · 20%", "Without it 3 · 60%"],
        ),
        (
            "a &#34;key&#34;",
            &["c:\\temp \"x\" 1 · 20%", "Without it 4 · 80%"],
        ),
    ] {
        assert_eq!(issue.counts(key), expected, "{key}");
    }
    // Those of an older Event are the same.
    let older = browser.open(&issue.link("Older").unwrap()).await;
    assert_eq!(older.counts("region"), issue.counts("region"));

    // A click finds the Issues with an Event that has the value.
    let found = browser.open(&issue.count_links("region")[0]).await;
    assert_eq!(titles(&found), ["Another Issue", "It broke"]);
    let found = browser.open(&issue.count_links("region")[1]).await;
    assert_eq!(titles(&found), ["It broke"]);
    let found = browser.open(&issue.count_links("a &#34;key&#34;")[0]).await;
    assert_eq!(titles(&found), ["It broke"]);
    // No search can ask for an empty value.
    assert_eq!(issue.count_links("plan").len(), 1);
}

#[tokio::test]
async fn a_tag_with_a_new_value_on_every_event_keeps_only_the_most_frequent() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    for number in 0..300 {
        // After 100 Events, every other one is of the same customer.
        let customer = match number {
            100.. if number % 2 == 0 => "late".to_owned(),
            _ => format!("customer {number}"),
        };
        let tags = json!({ "request": number, "customer": customer, "shard": number % 30 });
        sdk.capture(&event_id(number), &tagged(tags)).await;
    }
    until_processed(&mut browser, &sdk, 1000).await;

    let issue = browser.open(ISSUE).await;
    let events = |row: &String| {
        let (rest, _) = row.rsplit_once(" · ").unwrap();
        rest.rsplit_once(' ').unwrap().1.parse::<u32>().unwrap()
    };
    let requests = issue.counts("request");
    assert_eq!(requests.len(), 31);
    assert!(requests[..30].iter().all(|row| row.ends_with(" 1 · <1%")));
    assert_eq!(requests[30], "Other values 270 · 90%");
    let customers = issue.counts("customer");
    assert_eq!(customers[0], "late 100 · 33%");
    assert_eq!(customers.len(), 31);
    assert_eq!(customers.iter().map(events).sum::<u32>(), 300);
    // As many values as fit are counted exactly.
    let shards = issue.counts("shard");
    assert_eq!(shards.len(), 30);
    assert!(shards.iter().all(|row| row.ends_with(" 10 · 3%")));
}

#[tokio::test]
async fn whatever_the_tags_are_their_breakdown_stays_small() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let long = "<".repeat(200);
    for number in 0..40 {
        // Half of the keys are new each time, and the values differ only beyond what is kept of them, or
        // are as long as fits.
        let mut tags = serde_json::Map::new();
        for key in 0..45 {
            tags.insert(format!("{number}-{key}"), json!(number));
            let value = format!("{number:03}{}", &long[3..]);
            tags.insert(format!("same {key:02}"), value.into());
        }
        tags.insert("long".to_owned(), format!("{long}{number}").into());
        sdk.capture(&event_id(number), &tagged(tags.into())).await;
    }
    until_processed(&mut browser, &sdk, 1000).await;

    let issue = browser.open(ISSUE).await;
    issue.shows("Only the first 100 Tags of an Issue are counted.");
    let tags = issue.html.split_once("<aside").unwrap().1;
    assert_eq!(tags.matches("<h3").count(), 100);
    // Those that begin the same are one, and no search can ask for it.
    assert_eq!(issue.counts("long"), [format!("{long}… 40 · 100%")]);
    assert_eq!(issue.count_links("long").len(), 0);
    let same = issue.counts("same 44");
    assert!(
        same.last().unwrap().starts_with("Other values "),
        "{same:?}"
    );
    let found = browser.open(&issue.count_links("same 44")[0]).await;
    assert_eq!(titles(&found), ["It broke"]);
    assert!(issue.html.len() < 1_000_000, "{}", issue.html.len());
}

/// The title of the Issue that is previewed, if there is one.
fn previewed(page: &Page) -> Option<String> {
    let (_, preview) = page.html.split_once("<h2 id=\"preview-title\">")?;
    Some(preview.split('<').next().unwrap().to_owned())
}

#[tokio::test]
async fn an_issue_opens_beside_the_list_which_keeps_its_place_and_search() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    create_project(&mut browser, "Till").await;
    for number in 0..120 {
        let title = format!("Card {number}");
        let event = json!({
            "message": title, "fingerprint": [title], "environment": "production",
            "timestamp": minutes_ago(number + 10),
        });
        sdk.capture(&event_id(number), &event).await;
    }
    until_processed(&mut browser, &sdk, 1000).await;

    for list in ["/issues", "/projects/1/issues"] {
        let first = format!("{list}?q=card&state=all&environment=production");
        let first = browser.open(&first).await;
        assert_eq!(previewed(&first), None);
        let second = browser.open(&first.link("Older Issues").unwrap()).await;
        let chosen = &second.issues()[7];
        assert_eq!(chosen.title, "Card 57");

        let page = browser.open(&chosen.link).await;
        assert_eq!(previewed(&page).unwrap(), "Card 57");
        assert_eq!(titles(&page), titles(&second));
        assert_eq!(page.field("q").attributes["value"], "card");
        assert_eq!(page.field("environment").attributes["value"], "production");
        // Only its row is marked, and the address leads to that.
        let id = chosen.link.split_once('#').unwrap().1;
        let marked = page.tags().into_iter().filter(|tag| {
            let is_row = tag
                .attributes
                .get("id")
                .is_some_and(|it| it.starts_with("issue-"));
            is_row && tag.attributes.contains_key("aria-current")
        });
        let marked: Vec<_> = marked.map(|tag| tag.attributes["id"].clone()).collect();
        assert_eq!(marked, [id]);

        // From there, to the next one and back to the list.
        let next = browser.open(&page.issues()[8].link).await;
        assert_eq!(previewed(&next).unwrap(), "Card 58");
        assert_eq!(titles(&next), titles(&second));
        let closed = next.link("Close preview").unwrap();
        assert!(closed.ends_with(&next.issues()[8].link.split_once('#').unwrap().1));
        let closed = browser.open(&closed).await;
        assert_eq!(previewed(&closed), None);
        assert_eq!(titles(&closed), titles(&second));
        // Another list starts without one.
        for other in ["Older Issues", "Latest Issues", "Open"] {
            let other = browser.open(&page.link(other).unwrap()).await;
            assert_eq!(previewed(&other), None, "{}", other.address);
        }
        let searched = browser.submit(&page, "Search", &[("q", "card")]).await;
        assert_eq!(previewed(&searched), None);
    }
    // It is one of the Project that the list is of.
    for wrong in [
        "/projects/2/issues?preview=1",
        "/projects/1/issues?preview=999",
        "/issues?preview=999",
        "/issues?preview=one",
    ] {
        assert_eq!(browser.open(wrong).await.status, 404, "{wrong}");
    }
}

#[tokio::test]
async fn a_preview_shows_what_is_needed_to_decide_and_leads_to_the_rest() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop <1>").await);
    let frames: Vec<_> = (1..=8)
        .map(|number| {
            json!({
                "function": format!("step_{number}"), "filename": "shop/cart.py", "lineno": number,
                "in_app": number == 7, "context_line": format!("call_{number}(<order>)"),
            })
        })
        .collect();
    let event = |minutes, release| {
        json!({
            "fingerprint": ["1"], "timestamp": minutes_ago(minutes), "release": release,
            "environment": "staging",
            "exception": [
                { "type": "KeyError", "value": "the cause" },
                {
                    "type": "ValueError", "value": "no price for <b>tea</b>",
                    "stacktrace": { "frames": frames }, "mechanism": { "handled": false },
                },
            ],
        })
    };
    sdk.capture(&event_id(1), &event(5, "shop@2")).await;
    sdk.capture(&event_id(2), &event(90, "shop@1")).await;
    let message = json!({ "message": "Only said", "timestamp": minutes_ago(1) });
    sdk.capture(&event_id(3), &message).await;
    until_processed(&mut browser, &sdk, 1000).await;

    let page = browser.open("/issues?preview=1").await;
    assert_eq!(
        previewed(&page).unwrap(),
        "ValueError: no price for &#60;b&#62;tea&#60;/b&#62;"
    );
    let (_, preview) = page.html.split_once("<aside").unwrap();
    assert!(preview.contains("<b>2 Events</b> · Shop &#60;1&#62; · Open"));
    assert!(preview.contains("First seen 31 Dec 2029, 22:30 UTC"));
    assert!(preview.contains("Last seen 31 Dec 2029, 23:55 UTC"));
    assert_eq!(
        page.section("Latest Event").unwrap(),
        "Happened 31 Dec 2029, 23:55 UTC Release shop@2 Environment staging"
    );
    // The newest frames, and the source of the newest that is the application's own.
    assert_eq!(
        page.section("Stack trace").unwrap(),
        "ValueError Unhandled no price for <b>tea</b> step_8 shop/cart.py:8 \
        step_7 shop/cart.py:7 Own code 7 call_7(<order>) step_6 shop/cart.py:6 \
        step_5 shop/cart.py:5 step_4 shop/cart.py:4 3 more frames are on the page of the Issue."
    );
    assert_eq!(page.link("Open Issue").unwrap(), ISSUE);
    browser.open(ISSUE).await.shows(">Payload as JSON</a>");

    let page = browser.open("/projects/1/issues?preview=2").await;
    assert_eq!(page.section("Message").unwrap(), "Only said");
    assert_eq!(page.section("Stack trace"), None);
    let file = format!("events/p1/2030-01-01/{}.json.gz", event_id(3));
    std::fs::remove_file(server.data_dir().join(file)).unwrap();
    let page = browser.open("/projects/1/issues?preview=2").await;
    assert_eq!(previewed(&page).unwrap(), "Only said");
    page.shows("cannot be read.");
}
