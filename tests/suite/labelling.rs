//! Labels: putting them on Issues, finding Issues by them, and renaming and deleting them.

use serde_json::json;

use crate::support::{
    browser::{Browser, Page},
    people::set_up,
    sdk::{Sdk, create_project, event_id, until_processed},
    server::TestServer,
    shop::{ISSUE, Shop, history, state},
};

/// The first Issue in the preview beside the list of all.
const PREVIEW: &str = "/issues?preview=1";

fn titles(page: &Page) -> Vec<String> {
    page.issues().into_iter().map(|issue| issue.title).collect()
}

/// What the filter of a list offers, each with the value of its option. The first is the one that is chosen.
fn offered(page: &Page) -> Vec<(String, String)> {
    let (_, choice) = page.html.split_once("<select id=\"label\"").unwrap();
    let choice = choice.split("</select>").next().unwrap();
    let options = choice.split("<option value=\"").skip(1);
    let mut options: Vec<_> = options
        .map(|option| {
            let (value, rest) = option.split_once('"').unwrap();
            let name = rest.split_once('>').unwrap().1.split('<').next().unwrap();
            let is_chosen = rest.starts_with(" selected");
            (!is_chosen, name.to_owned(), value.to_owned())
        })
        .collect();
    options.sort_by_key(|(is_other, ..)| *is_other);
    let options = options.into_iter();
    options.map(|(_, name, value)| (name, value)).collect()
}

/// The value with which a list is filtered by the Label called `name`.
fn value_of(page: &Page, name: &str) -> String {
    let offered = offered(page).into_iter();
    let mut named = offered.filter(|(offered, _)| offered == name);
    named.next().expect("the filter offers it").1
}

/// Puts the Label called `name` on the Issue called `title`, through the preview beside the list of all.
async fn put_on(browser: &mut Browser, title: &str, name: &str) {
    let found = browser
        .open(&format!("/issues?state=all&q=title:%22{title}%22"))
        .await;
    let issues = found.issues();
    assert_eq!((found.status, issues.len()), (200, 1), "{title}");
    let preview = browser.open(&issues[0].link).await;
    let added = browser
        .submit(&preview, "Add Label", &[("name", name)])
        .await;
    assert!(added.labels().iter().any(|it| it == name), "{title}");
}

/// An Event of an Issue called `title`, at so many minutes before the server's start, with a Tag to find it by.
fn event(title: &str, minutes: i64) -> serde_json::Value {
    json!({
        "message": title, "fingerprint": [title], "tags": { "title": title },
        "timestamp": 1_893_456_000 - 60 * minutes,
    })
}

#[tokio::test]
async fn lists_show_the_labels_of_all_projects_and_filter_by_one() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let mut sdks = Vec::new();
    for (minutes, project, titles) in [
        (10, "Shop", ["One", "Two"]),
        (20, "Till", ["Three", "Four"]),
    ] {
        let sdk = Sdk::new(&create_project(&mut browser, project).await);
        for (number, title) in titles.iter().enumerate() {
            let event = event(title, minutes + number as i64);
            sdk.capture(&event_id(number), &event).await;
        }
        until_processed(&mut browser, &sdk, 100).await;
        sdks.push(sdk);
    }
    for (title, name) in [
        ("One", "Checkout"),
        ("One", "a <b>"),
        ("Three", "Checkout"),
        ("Four", "a <b>"),
    ] {
        put_on(&mut browser, title, name).await;
    }

    let all = browser.open("/issues").await;
    let labels = |title: &str| {
        let mut issues = all.issues().into_iter();
        issues.find(|issue| issue.title == title).unwrap().labels
    };
    assert_eq!(labels("One"), ["a <b>", "Checkout"]);
    assert_eq!(labels("Two"), [""; 0]);
    assert_eq!(labels("Three"), ["Checkout"]);
    let names: Vec<_> = offered(&all).into_iter().map(|it| it.0).collect();
    assert_eq!(names, ["Any", "a &#60;b&#62;", "Checkout"]);

    // Every Project offers those of the Organisation, and finds its own Issues.
    let checkout = value_of(&all, "Checkout");
    let filter = [("label", &checkout[..])];
    let found = browser.submit(&all, "Search", &filter).await;
    assert_eq!(found.address, format!("/issues?label={checkout}"));
    assert_eq!(titles(&found), ["One", "Three"]);
    assert_eq!(offered(&found)[0].0, "Checkout");
    for (project, title) in [(1, "One"), (2, "Three")] {
        let list = browser.open(&format!("/projects/{project}/issues")).await;
        let found = browser.submit(&list, "Search", &filter).await;
        assert_eq!(titles(&found), [title]);
    }

    // Together with the rest of a search.
    let with = |rest: &str| format!("/issues?label={checkout}{rest}");
    for (rest, expected) in [
        ("&q=three", &["Three"][..]),
        ("&q=two", &[]),
        ("&q=title:One", &["One"]),
        ("&state=resolved", &[]),
        ("&state=all", &["One", "Three"]),
    ] {
        let found = browser.open(&with(rest)).await;
        assert_eq!(found.status, 200);
        assert_eq!(titles(&found), expected, "{rest}");
    }

    // The order and the state are those of now.
    sdks[1].capture(&event_id(50), &event("Three", 5)).await;
    until_processed(&mut browser, &sdks[1], 101).await;
    let found = browser.open(&with("")).await;
    assert_eq!(titles(&found), ["Three", "One"]);
    let done = browser
        .act_on(&found, &["Three"], "Resolve selected", &[])
        .await;
    assert!(
        done.address.starts_with(&with("#issue-")),
        "{}",
        done.address
    );
    assert_eq!(titles(&done), ["One"]);
    let resolved = browser.open(&done.link("Resolved").unwrap()).await;
    assert_eq!(titles(&resolved), ["Three"]);
    // A Regression opens it again.
    sdks[1].capture(&event_id(51), &event("Three", 4)).await;
    until_processed(&mut browser, &sdks[1], 102).await;
    assert_eq!(titles(&browser.open(&with("")).await), ["Three", "One"]);

    // Once its Label is removed, the Issue leaves the list, which opens at the next one.
    let found = browser.open(&with("")).await;
    let preview = browser.open(&found.issues()[0].link).await;
    let removed = browser.submit(&preview, "Remove Label Checkout", &[]).await;
    assert_eq!(titles(&removed), ["One"]);
    let next = found.issues()[1].link.split_once('#').unwrap().1.to_owned();
    assert!(
        removed.address.ends_with(&format!("#{next}")),
        "{}",
        removed.address
    );
    assert_eq!(browser.open("/issues?label=x").await.status, 404);
}

#[tokio::test]
async fn a_list_with_a_label_has_pages_without_gaps_or_repeats() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    for number in 0..70 {
        let event = event(&format!("Card {number}"), 100 + number);
        sdk.capture(&event_id(number as usize), &event).await;
    }
    until_processed(&mut browser, &sdk, 1000).await;
    // All but every tenth.
    let labelled = (0..70).filter(|number| number % 10 != 0);
    let mut expected: Vec<_> = labelled.map(|number| format!("Card {number}")).collect();
    for title in &expected {
        put_on(&mut browser, title, "Checkout").await;
    }
    let checkout = value_of(&browser.open("/issues").await, "Checkout");
    // With a search that is true of all, too.
    for (round, search) in ["", "&q=card"].into_iter().enumerate() {
        let list = format!("/issues?label={checkout}{search}");
        let first = browser.open(&list).await;
        assert_eq!(titles(&first), expected[..50], "{search}");
        // Two get Events before the next page is opened, one of them from that page. Both keep their places.
        for (number, title) in ["Card 3", "Card 68"].into_iter().enumerate() {
            let more = 2 * round + number;
            let event = event(title, 50 - more as i64);
            sdk.capture(&event_id(100 + more), &event).await;
        }
        until_processed(&mut browser, &sdk, 1001 + round).await;
        let second = browser.open(&first.link("Older Issues").unwrap()).await;
        assert_eq!(titles(&second), expected[50..], "{search}");
        assert_eq!(second.link("Older Issues"), None);
        expected.retain(|title| title != "Card 3" && title != "Card 68");
        expected.splice(0..0, ["Card 68".to_owned(), "Card 3".to_owned()]);
    }
}

#[tokio::test]
async fn labels_are_created_on_an_issue_and_put_on_others_and_taken_off() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let issue = shop.see(ISSUE).await;
    assert_eq!(issue.labels(), [""; 0]);

    let name = [("name", "  needs   <design> ")];
    let added = shop.browser.submit(&issue, "Add Label", &name).await;
    assert_eq!((added.status, &added.address[..]), (200, ISSUE));
    assert_eq!(added.labels(), ["needs <design>"]);
    // The preview does the same, and stays open beside the list.
    let preview = shop.browser.open(PREVIEW).await;
    assert_eq!(preview.labels(), ["needs <design>"]);
    let name = [("name", "Checkout")];
    let added = shop.browser.submit(&preview, "Add Label", &name).await;
    assert_eq!(added.address, format!("{PREVIEW}#issue-1"));
    assert_eq!(added.labels(), ["Checkout", "needs <design>"]);
    // However it is written, it is the same one. To add it once more changes nothing.
    let name = [("name", "CHECKOUT")];
    let again = shop.browser.submit(&added, "Add Label", &name).await;
    assert_eq!(again.labels(), ["Checkout", "needs <design>"]);

    let issue = shop.browser.open(ISSUE).await;
    let removed = shop
        .browser
        .submit(&issue, "Remove Label Checkout", &[])
        .await;
    assert_eq!((removed.status, &removed.address[..]), (200, ISSUE));
    assert_eq!(removed.labels(), ["needs <design>"]);
    // A colleague who still sees it there can press the button, too.
    let removed = shop
        .browser
        .submit(&again, "Remove Label Checkout", &[])
        .await;
    assert_eq!(removed.address, format!("{PREVIEW}#issue-1"));
    assert_eq!(removed.labels(), ["needs <design>"]);

    let issue = shop.browser.open(ISSUE).await;
    let expected = [
        "Label “Checkout” removed by Amira Khan",
        "Label “Checkout” added by Amira Khan",
        "Label “needs &#60;design&#62;” added by Amira Khan",
        "New Issue",
    ];
    assert_eq!(history(&issue), expected);
}

#[tokio::test]
async fn labels_do_not_stand_in_the_way_of_resolving_an_issue() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let seen = shop.see(ISSUE).await;
    let name = [("name", "Checkout")];
    shop.browser.submit(&seen, "Add Label", &name).await;
    // Whoever opened the page before can still resolve it, as nobody else did.
    let resolved = shop.browser.submit(&seen, "Resolve now", &[]).await;
    assert_eq!((resolved.status, &state(&resolved)[..]), (200, "Resolved"));
    assert_eq!(resolved.labels(), ["Checkout"]);
}

/// The Labels on their own page, each with how many Issues have it: "Checkout: 2 Issues".
fn managed(page: &Page) -> Vec<String> {
    let rows = page.html.split("<li class=\"managed-label\">").skip(1);
    rows.map(|row| {
        let after = |start: &str| {
            let rest = row.split_once(start).unwrap().1;
            rest.split('<').next().unwrap().to_owned()
        };
        let name = after("class=\"label\">");
        format!("{name}: {}", after("class=\"help\">"))
    })
    .collect()
}

#[tokio::test]
async fn a_label_is_renamed_everywhere_and_deleting_it_takes_it_off_its_issues() {
    let mut shop = Shop::open().await;
    let list = shop.browser.open("/issues").await;
    let labels = list.link("Labels").unwrap();
    shop.browser.open(&labels).await.shows("No Labels yet");
    for title in ["One", "Two"] {
        shop.send(title, "").await;
    }
    shop.see(ISSUE).await;
    for issue in [ISSUE, "/projects/1/issues/2"] {
        let page = shop.browser.open(issue).await;
        let name = [("name", "Checkout")];
        shop.browser.submit(&page, "Add Label", &name).await;
    }
    let issue = shop.browser.open(ISSUE).await;
    let name = [("name", "Till")];
    let labelled = shop.browser.submit(&issue, "Add Label", &name).await;
    let filter = value_of(&shop.browser.open("/issues").await, "Checkout");
    let filter = format!("/issues?label={filter}");

    let page = shop.browser.open(&labels).await;
    assert_eq!(managed(&page), ["Checkout: 2 Issues", "Till: 1 Issue"]);
    // Only the letters, which makes it no other name.
    for (typed, name) in [("checkout", "checkout"), ("  Pay  <ments>", "Pay <ments>")] {
        let page = shop.browser.open(&labels).await;
        let typed = [("name", typed)];
        let renamed = shop.browser.submit(&page, "Save name", &typed).await;
        assert_eq!((renamed.status, &renamed.address), (200, &labels));
        let issue = shop.browser.open(ISSUE).await;
        assert_eq!(issue.labels(), [name, "Till"]);
        let found = shop.browser.open(&filter).await;
        assert_eq!(titles(&found), ["Two", "One"]);
        assert_eq!(found.issues()[0].labels, [name]);
    }
    let page = shop.browser.open(&labels).await;
    for (typed, problem) in [
        (" TILL ", "Another Label has this name."),
        ("  ", "Enter a name."),
        (&"a".repeat(101), "Use at most 100 characters."),
    ] {
        let typed = [("name", typed)];
        let refused = shop.browser.submit(&page, "Save name", &typed).await;
        assert_eq!(refused.status, 422, "{problem}");
        assert!(refused.html.contains(problem), "{}", refused.html);
        assert!(refused.html.contains("<details class=\"inline\" open>"));
        assert_eq!(refused.form("Save name").1["name"], typed[0].1);
        assert_eq!(managed(&refused), managed(&page));
    }

    page.shows("It will be taken off 2 Issues.");
    let deleted = shop.browser.submit(&page, "Delete Label", &[]).await;
    assert_eq!((deleted.status, &deleted.address), (200, &labels));
    assert_eq!(managed(&deleted), ["Till: 1 Issue"]);
    let issue = shop.browser.open(ISSUE).await;
    assert_eq!(issue.labels(), ["Till"]);
    // The history keeps the name that it had each time.
    let expected = [
        "Label “Pay &#60;ments&#62;” deleted by Amira Khan",
        "Label “Till” added by Amira Khan",
        "Label “Checkout” added by Amira Khan",
        "New Issue",
    ];
    assert_eq!(history(&issue), expected);
    // Whoever still has the old pages open finds out.
    let found = shop.browser.open(&filter).await;
    found.shows("This Label does not exist any more");
    assert_eq!(offered(&found)[0].0, "Deleted Label");
    let again = shop.browser.submit(&page, "Delete Label", &[]).await;
    assert_eq!(managed(&again), ["Till: 1 Issue"]);
    let name = [("name", "Till")];
    assert_eq!(
        shop.browser.submit(&page, "Save name", &name).await.status,
        404
    );
    let removed = shop
        .browser
        .submit(&labelled, "Remove Label Checkout", &[])
        .await;
    assert_eq!(
        (removed.status, removed.labels()),
        (200, vec!["Till".into()])
    );
    // The name is free again, for another Label.
    let name = [("name", "Pay <ments>")];
    shop.browser.submit(&issue, "Add Label", &name).await;
    assert_eq!(shop.browser.open(&filter).await.issues().len(), 0);
}

/// Nobody can change an Archived Project (ADR 0012), so deleting a Label leaves its Issues as they are, and the Label
/// with them.
#[tokio::test]
async fn deleting_a_label_leaves_the_issues_of_archived_projects() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    for (number, (project, title)) in [("Shop", "One"), ("Till", "Two")].into_iter().enumerate() {
        let sdk = Sdk::new(&create_project(&mut browser, project).await);
        sdk.capture(&event_id(number), &event(title, 10)).await;
        until_processed(&mut browser, &sdk, 100).await;
        put_on(&mut browser, title, "Checkout").await;
    }
    let mut pages = Vec::new();
    for (project, title) in [(1, "One"), (2, "Two")] {
        let list = browser.open(&format!("/projects/{project}/issues")).await;
        let mut issues = list.issues().into_iter();
        let preview = issues.find(|it| it.title == title).unwrap().link;
        let issue = preview
            .split("preview=")
            .nth(1)
            .unwrap()
            .split('#')
            .next()
            .unwrap();
        pages.push(format!("/projects/{project}/issues/{issue}"));
    }
    let [shop, till] = &pages[..] else {
        unreachable!()
    };
    let before = history(&browser.open(till).await);
    let settings = browser.open("/projects/2/settings").await;
    let archived = browser.submit(&settings, "Archive Project", &[]).await;
    archived.shows("Archived on");

    let labels = browser.open("/labels").await;
    assert_eq!(
        managed(&labels),
        ["Checkout: 1 Issue, and 1 in an Archived Project"]
    );
    labels.shows("It will be taken off 1 Issue.</b> It stays on 1 in an Archived Project");
    let deleted = browser.submit(&labels, "Delete Label", &[]).await;
    assert_eq!(
        managed(&deleted),
        ["Checkout: 0 Issues, and 1 in an Archived Project"]
    );
    assert_eq!(browser.open(shop).await.labels(), [""; 0]);
    let issue = browser.open(till).await;
    assert_eq!(issue.labels(), ["Checkout"]);
    assert_eq!(history(&issue), before);

    // Once it is unarchived, the Label can go.
    let settings = browser.open("/projects/2/settings").await;
    let unarchived = browser.submit(&settings, "Unarchive Project", &[]).await;
    assert_eq!(unarchived.status, 200, "{}", unarchived.html);
    let labels = browser.open("/labels").await;
    labels.shows("It will be taken off 1 Issue.");
    let deleted = browser.submit(&labels, "Delete Label", &[]).await;
    deleted.shows("No Labels yet");
    let issue = browser.open(till).await;
    assert_eq!(issue.labels(), [""; 0]);
    assert_eq!(history(&issue)[0], "Label “Checkout” deleted by Amira Khan");
}

#[tokio::test]
async fn a_label_that_cannot_be_added_changes_nothing_and_the_form_says_why() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.send("Another", "").await;
    shop.see(ISSUE).await;
    for address in [ISSUE, PREVIEW] {
        let page = shop.browser.open(address).await;
        for (typed, problem) in [
            (" ", "Enter a name."),
            (&"é".repeat(101)[..], "Use at most 100 characters."),
            ("a\u{7}", "Use only ordinary characters."),
        ] {
            let name = [("name", typed)];
            let refused = shop.browser.submit(&page, "Add Label", &name).await;
            assert_eq!(refused.status, 422, "{problem}");
            assert!(refused.html.contains(problem), "{}", refused.html);
            assert!(refused.html.contains("<details class=\"inline\" open>"));
            assert_eq!(refused.form("Add Label").1["name"], typed);
            assert_eq!(refused.labels(), [""; 0]);
        }
    }

    // An Issue has at most 20, and the Organisation 200.
    let mut page = shop.browser.open(ISSUE).await;
    for number in 0..20 {
        let name = [("name", &format!("Label {number}")[..])];
        page = shop.browser.submit(&page, "Add Label", &name).await;
    }
    let name = [("name", "One more")];
    let refused = shop.browser.submit(&page, "Add Label", &name).await;
    assert_eq!((refused.status, refused.labels().len()), (422, 20));
    assert!(refused.html.contains("This Issue has 20 Labels"));
    let one = [("name", "Label 7")];
    let same = shop.browser.submit(&page, "Add Label", &one).await;
    assert_eq!((same.status, same.labels().len()), (200, 20));
    let mut other = shop.browser.open("/projects/1/issues/2").await;
    for number in 20..200 {
        let name = format!("Label {number}");
        let typed = [("name", &name[..])];
        other = shop.browser.submit(&other, "Add Label", &typed).await;
        let button = format!("Remove Label {name}");
        other = shop.browser.submit(&other, &button, &[]).await;
    }
    let name = [("name", "One more")];
    let refused = shop.browser.submit(&other, "Add Label", &name).await;
    assert_eq!((refused.status, refused.labels().len()), (422, 0));
    assert!(refused.html.contains("There are 200 Labels"));
    let added = shop.browser.submit(&other, "Add Label", &one).await;
    assert_eq!(
        (added.status, added.labels()),
        (200, vec!["Label 7".into()])
    );

    // What no form sends.
    let (action, mut fields) = other.form("Add Label");
    fields.insert("name".into(), "Label 8".into());
    for address in [
        action.replace("issues/2", "issues/99"),
        action.replace("projects/1", "projects/99"),
        format!("{action}/x/remove"),
        "/labels/999".into(),
    ] {
        let refused = shop.browser.post(&address, &fields).await;
        assert_eq!(refused.status, 404, "{address}");
    }
    // An Issue is only labelled through its own Project.
    create_project(&mut shop.browser, "Till").await;
    let elsewhere = action.replace("projects/1", "projects/2");
    assert_eq!(shop.browser.post(&elsewhere, &fields).await.status, 404);
    let remove = format!("{elsewhere}/8/remove");
    assert_eq!(shop.browser.post(&remove, &fields).await.status, 404);
    let issue = shop.browser.open("/projects/1/issues/2").await;
    assert_eq!(issue.labels(), ["Label 7"]);
}

#[tokio::test]
async fn viewers_see_labels_and_filter_by_them_and_contributors_change_them() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let issue = shop.see(ISSUE).await;
    let name = [("name", "Checkout")];
    let issue = shop.browser.submit(&issue, "Add Label", &name).await;
    let labels = shop.browser.open("/labels").await;
    let Shop {
        mut server,
        browser: owner,
        ..
    } = shop;
    for (role, may) in [("viewer", false), ("contributor", true)] {
        server = server.stop().await.with_role(role).await.start().await;
        let mut browser = owner.on(&server);
        for address in [ISSUE, PREVIEW] {
            let page = browser.open(address).await;
            assert_eq!(page.labels(), ["Checkout"], "{role}");
            assert_eq!(page.offers("Add Label"), may, "{role}");
            assert_eq!(page.offers("Remove Label"), may, "{role}");
        }
        let list = browser.open("/issues").await;
        let filter = value_of(&list, "Checkout");
        let found = browser.submit(&list, "Search", &[("label", &filter)]).await;
        assert_eq!(found.issues()[0].labels, ["Checkout"]);
        let page = browser.open(&list.link("Labels").unwrap()).await;
        assert_eq!(managed(&page), ["Checkout: 1 Issue"]);
        assert_eq!(page.offers("Save name"), may, "{role}");
        assert_eq!(page.offers("Delete Label"), may, "{role}");

        // The forms that they had when they were an Owner.
        let expected = if may { 200 } else { 403 };
        for (page, button, name) in [
            (&issue, "Add Label", "Till"),
            (&issue, "Remove Label", ""),
            (&labels, "Save name", "Payments"),
            (&labels, "Delete Label", ""),
        ] {
            let done = browser.submit(page, button, &[("name", name)]).await;
            assert_eq!(done.status, expected, "{role}: {button}");
        }
        let left = if may {
            "Till: 1 Issue"
        } else {
            "Checkout: 1 Issue"
        };
        assert_eq!(managed(&browser.open("/labels").await), [left]);
    }
}
