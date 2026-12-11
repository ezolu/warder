//! Acting on many Issues at once: which are selected in a list, what becomes of each, and what the list says then.

use std::{collections::BTreeSet, time::Duration};

use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    browser::{Browser, ListedIssue, Page},
    people::set_up,
    sdk::{Sdk, create_project, event_id, open_until_it_shows, until_processed},
    server::TestServer,
    shop::{history, state},
    soon,
};

/// Two Projects, Shop and Till, with these Issues, and one more in each, which is at the top. The one that is named
/// first was seen last.
async fn open_with(shop: &[&str], till: &[&str]) -> (TestServer, Browser) {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    for (project, titles) in [("Shop", shop), ("Till", till)] {
        let sdk = Sdk::new(&create_project(&mut browser, project).await);
        for (number, title) in titles.iter().enumerate() {
            let event = json!({
                "message": title, "fingerprint": [title], "environment": "production",
                "timestamp": 1_893_456_000 - 60 * (number as i64 + 10),
            });
            sdk.capture(&event_id(number), &event).await;
        }
        until_processed(&mut browser, &sdk, 1000).await;
    }
    (server, browser)
}

fn titles(page: &Page) -> Vec<String> {
    page.issues().into_iter().map(|issue| issue.title).collect()
}

/// The page of an Issue in a list.
fn address_of(issue: &ListedIssue) -> String {
    let (_, id) = issue.link.split_once("preview=").unwrap();
    let id = id.split(['&', '#']).next().unwrap();
    let project = if issue.project == "Shop" { 1 } else { 2 };
    format!("/projects/{project}/issues/{id}")
}

/// What the page says about each Issue that someone acted on: "2 Issues were resolved: One, Two".
fn results(page: &Page) -> Vec<String> {
    let Some((_, results)) = page.html.split_once("class=\"banner results\"") else {
        return Vec::new();
    };
    let groups = results
        .split("</section>")
        .next()
        .unwrap()
        .split("<summary>");
    let groups = groups.skip(1).map(|group| {
        let (summary, rest) = group.split_once("</summary>").unwrap();
        let summary = summary.rsplit("</svg>").next().unwrap();
        let names = rest.split("</li>").filter_map(|row| row.split_once("<li>"));
        let names = names.map(|(_, row)| {
            let row = row.trim_end_matches("</a>");
            row.rsplit('>').next().unwrap().to_owned()
        });
        // Their order says nothing.
        let names: BTreeSet<_> = names.collect();
        let names: Vec<_> = names.into_iter().collect();
        format!("{summary}: {}", names.join(", "))
    });
    groups.collect()
}

#[tokio::test]
async fn issues_of_several_projects_are_resolved_muted_and_opened_together() {
    let (_server, mut browser) = open_with(&["One", "Two"], &["Three", "Four"]).await;
    let chosen = ["One", "Three"];
    let until = [("until", "2030-01-02T06:00")];
    let volume = [("events", "10"), ("within", "3600")];
    for (button, values, now, said, happened) in [
        (
            "Resolve selected",
            &[][..],
            "Resolved",
            "were resolved",
            "Resolved",
        ),
        ("Open selected", &[], "Open", "were opened", "Opened again"),
        (
            "Resolve selected in next Release",
            &[],
            "Open",
            "will be resolved in the next Release",
            "Set to be resolved in the next Release",
        ),
        (
            "Mute selected forever",
            &[],
            "Muted",
            "were muted",
            "Muted forever",
        ),
        ("Open selected", &[], "Open", "were opened", "Mute ended"),
        (
            "Mute selected until then",
            &until,
            "Muted",
            "were muted",
            "Muted until 2 Jan 2030, 06:00 UTC",
        ),
        (
            "Mute selected until that many",
            &volume,
            "Muted",
            "were muted",
            "Muted until 10 Events arrive within 1 hour",
        ),
    ] {
        let list = browser.open("/issues?state=all").await;
        let done = browser.act_on(&list, &chosen, button, values).await;
        assert_eq!(done.status, 200, "{button}");
        assert_eq!(results(&done), [format!("2 Issues {said}: One, Three")]);
        for issue in done.issues() {
            let page = browser.open(&address_of(&issue)).await;
            let last = history(&page)[0].clone();
            if chosen.contains(&issue.title.as_str()) {
                assert_eq!(state(&page), now, "{button}");
                assert_eq!(last, format!("{happened} by Amira Khan"));
            } else {
                assert_eq!((state(&page), &last[..]), ("Open".to_owned(), "New Issue"));
            }
        }
    }
}

#[tokio::test]
async fn the_list_says_once_what_came_of_each_issue() {
    let (server, mut browser) = open_with(&["One", "Two <2>", "Three"], &["Four", "Five"]).await;
    let list = browser.open("/issues?state=all").await;
    browser
        .act_on(&list, &["Two <2>"], "Resolve selected", &[])
        .await;

    let list = browser.open("/issues?state=all").await;
    let address = |title: &str| {
        let issues = list.issues();
        address_of(issues.iter().find(|issue| issue.title == title).unwrap())
    };
    // While this list is open, a colleague mutes one, and another one is deleted.
    let colleagues = browser.open(&address("Three")).await;
    browser.submit(&colleagues, "Mute forever", &[]).await;
    let deleted = address("Five").rsplit('/').next().unwrap().to_owned();
    let database = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let sql = format!("PRAGMA foreign_keys = OFF; DELETE FROM issues WHERE id = {deleted}");
    database.execute_batch(&sql).unwrap();

    let selected = ["One", "Two <2>", "Three", "Four", "Five"];
    let done = browser
        .act_on(&list, &selected, "Resolve selected", &[])
        .await;
    assert_eq!(done.status, 200);
    let expected = [
        "2 Issues were resolved: Four, One",
        "1 Issue was like that already: Two &#60;2&#62;",
        "1 Issue changed while you were looking at it, and was skipped: Three",
        &format!("1 Issue does not exist any more: Issue {deleted}"),
    ];
    assert_eq!(results(&done), expected);
    assert!(
        done.issues()
            .iter()
            .all(|it| !it.select.as_ref().unwrap().is_checked)
    );
    for (title, now, entries) in [
        ("One", "Resolved", 2),
        ("Two <2>", "Resolved", 2),
        ("Three", "Muted", 2),
        ("Four", "Resolved", 2),
    ] {
        let page = browser.open(&address(title)).await;
        assert_eq!(
            (state(&page), history(&page).len()),
            (now.into(), entries),
            "{title}"
        );
    }
    assert_eq!(done.link("Three").unwrap(), address("Three"));
    let again = browser.open(&done.address).await;
    assert_eq!(results(&again), [""; 0]);

    // What a browser says that it did is not believed.
    for nonsense in [
        "",
        "x",
        "resolve",
        "resolve.c",
        "resolve.x1",
        "resolve.c1.",
        "<b>.cx",
    ] {
        let name = "warder_done".to_owned();
        browser.cookies.insert(name, nonsense.to_owned());
        let page = browser.open("/issues").await;
        assert_eq!((page.status, results(&page).len()), (200, 0), "{nonsense}");
    }
}

#[tokio::test]
async fn a_whole_page_is_selected_at_once_and_the_list_keeps_its_search_and_place() {
    let cards: Vec<_> = (0..120).map(|number| format!("Card {number}")).collect();
    let cards: Vec<_> = cards.iter().map(String::as_str).collect();
    let (_server, mut browser) = open_with(&cards, &[]).await;
    for list in ["/issues", "/projects/1/issues"] {
        let first = browser
            .open(&format!("{list}?q=card&environment=production"))
            .await;
        let second = browser.open(&first.link("Older Issues").unwrap()).await;
        let seen = titles(&second);
        assert_eq!(seen[0], "Card 50");
        let selected = [&seen[4][..], &seen[7], &seen[8]];
        let done = browser
            .act_on(&second, &selected, "Resolve selected", &[])
            .await;
        // The one below the last of them is now where that was.
        let next = second.issues()[9]
            .link
            .split_once('#')
            .unwrap()
            .1
            .to_owned();
        assert_eq!(done.address, format!("{}#{next}", second.address));
        assert!(done.html.contains(&format!("id=\"{next}\"")));
        assert_eq!(done.field("q").attributes["value"], "card");
        assert_eq!(done.field("environment").attributes["value"], "production");
        let mut expected = seen.clone();
        expected.retain(|title| !selected.contains(&title.as_str()));
        assert_eq!(titles(&done)[..47], expected);

        // If they stay in the list, it is the last of them.
        let button = "Resolve selected in next Release";
        let third = done.issues()[2].clone();
        let awaiting = browser.act_on(&done, &[&third.title], button, &[]).await;
        let row = third.link.split_once('#').unwrap().1;
        assert_eq!(awaiting.address, format!("{}#{row}", second.address));
        assert_eq!(titles(&awaiting), titles(&done));
        // At the end of a page, it is the one above.
        let last = awaiting.issues().pop().unwrap();
        if list == "/issues" {
            let done = browser
                .act_on(&awaiting, &[&last.title], "Mute selected forever", &[])
                .await;
            let above = &awaiting.issues()[awaiting.issues().len() - 2];
            assert!(
                done.address
                    .ends_with(above.link.split_once('#').unwrap().1)
            );
            let muted = browser.open("/issues?state=muted").await;
            browser
                .act_on(&muted, &[&last.title], "Open selected", &[])
                .await;
        }
    }

    let list = browser.open("/issues?q=card").await;
    assert!(
        list.issues()
            .iter()
            .all(|it| !it.select.as_ref().unwrap().is_checked)
    );
    let all = browser
        .open(&list.link("Select all on this page").unwrap())
        .await;
    assert_eq!(titles(&all), titles(&list));
    assert!(
        all.issues()
            .iter()
            .all(|it| it.select.as_ref().unwrap().is_checked)
    );
    let none = browser.open(&all.link("Select none").unwrap()).await;
    assert!(
        none.issues()
            .iter()
            .all(|it| !it.select.as_ref().unwrap().is_checked)
    );
    let seen = titles(&all);
    let seen: Vec<_> = seen.iter().map(String::as_str).collect();
    let done = browser.act_on(&all, &seen, "Resolve selected", &[]).await;
    assert_eq!(done.address, "/issues?q=card");
    assert!(results(&done)[0].starts_with("50 Issues were resolved: Card 0, "));
    assert!(
        titles(&done)
            .iter()
            .all(|title| !seen.contains(&title.as_str()))
    );
    assert_eq!(browser.open("/issues?select=some").await.status, 404);
}

#[tokio::test]
async fn a_mistake_changes_nothing_and_keeps_what_was_selected_and_typed() {
    let cards: Vec<_> = (0..52).map(|number| format!("Card {number}")).collect();
    let cards: Vec<_> = cards.iter().map(String::as_str).collect();
    let (_server, mut browser) = open_with(&cards, &["Till one"]).await;
    let is_selected = |page: &Page| {
        let issues = page.issues().into_iter();
        let issues = issues.filter(|issue| issue.select.as_ref().unwrap().is_checked);
        issues.map(|issue| issue.title).collect::<Vec<_>>()
    };
    for list in ["/issues?q=card", "/projects/1/issues?q=card"] {
        let page = browser.open(list).await;
        let selected = ["Card 3", "Card 11"];
        for (button, name, typed, problem) in [
            (
                "Mute selected until then",
                "until",
                "2029-12-31T23:59",
                "that are still to come.",
            ),
            (
                "Mute selected until that many",
                "events",
                "0",
                "Enter a whole number from 1",
            ),
        ] {
            let values = [(name, typed), ("within", "86400")];
            let refused = browser.act_on(&page, &selected, button, &values).await;
            assert_eq!(refused.status, 422, "{button}");
            assert!(refused.html.contains(problem), "{}", refused.html);
            assert!(refused.html.contains("<details class=\"inline\" open>"));
            assert!(refused.html.contains("<option value=\"86400\" selected>"));
            assert_eq!(is_selected(&refused), selected);
            assert_eq!(titles(&refused), titles(&page));
            assert_eq!(refused.form(button).1[name], typed);
            assert_eq!(refused.field("q").attributes["value"], "card");
            assert_eq!(results(&refused), [""; 0]);
        }
        let values = [("until", "2030-02-03T04:05"), ("within", "60")];
        let none = browser
            .act_on(&page, &[], "Mute selected until then", &values)
            .await;
        assert_eq!(none.status, 422);
        assert!(none.html.contains("Select at least one Issue."));
        assert_eq!(
            none.form("Mute selected until then").1["until"],
            "2030-02-03T04:05"
        );
        // Enter in a field does nothing but ask for a button.
        let first = page.html.split_once("name=\"listed\"").unwrap().0;
        assert!(
            first
                .rsplit_once("<form")
                .unwrap()
                .1
                .contains("<button class=\"on-enter\"")
        );
        let asks = browser
            .act_on(&page, &selected, "Choose what to do", &values)
            .await;
        assert_eq!(asks.status, 422);
        assert!(asks.html.contains("Press the button for what to do."));
        assert_eq!(is_selected(&asks), selected);
        assert_eq!(
            asks.form("Mute selected until then").1["until"],
            "2030-02-03T04:05"
        );
        // It can be put right from there.
        assert!(none.offers("Resolve selected"));

        // More than fit on a page are never selected together, unless the page was put together from two.
        let second = browser.open(&page.link("Older Issues").unwrap()).await;
        let (action, fields) = page.form("Resolve selected");
        let boxes = [page.issues(), second.issues()].concat().into_iter();
        let boxes: Vec<_> = boxes.map(|issue| issue.select.unwrap().value).collect();
        assert_eq!(boxes.len(), 52);
        let fields = fields.iter().map(|(name, value)| (&name[..], &value[..]));
        let fields: Vec<_> = fields
            .chain(boxes.iter().map(|value| ("issue", &value[..])))
            .collect();
        let many = browser.post_all(&action, &fields).await;
        assert_eq!(many.status, 422);
        assert!(
            many.html
                .contains("Select at most 50 Issues. Now it is 52.")
        );
        assert_eq!(is_selected(&many).len(), 50);
        // Those that are not on the page stay selected, too.
        let (_, elsewhere) = many
            .html
            .split_once("not on this page any more</legend>")
            .unwrap();
        let (elsewhere, _) = elsewhere.split_once("</fieldset>").unwrap();
        assert!(elsewhere.contains("> Card 50</label>") && elsewhere.contains("> Card 51</label>"));
        assert_eq!(elsewhere.matches(" checked>").count(), 2);
        assert_eq!(
            elsewhere
                .matches(&format!("value=\"{}\"", boxes[51]))
                .count(),
            1
        );

        for wrong in [
            &[("action", "resolve_in"), ("fixed_in", "1")][..],
            &[("action", "delete")],
            &[("action", "")],
            &[("issue", "1")],
            &[("issue", "one:two")],
            &[("state", "lost")],
            &[("within", "61"), ("action", "mute_until_volume")],
        ] {
            let refused = browser
                .act_on(&page, &selected, "Resolve selected", wrong)
                .await;
            assert_eq!(refused.status, 404, "{wrong:?}");
        }
        for issue in browser.open(list).await.issues().iter().take(12) {
            assert_eq!(
                history(&browser.open(&address_of(issue)).await),
                ["New Issue"]
            );
        }
    }
}

#[tokio::test]
async fn an_issue_that_changed_before_a_mistake_is_put_right_is_still_skipped() {
    let (_server, mut browser) = open_with(&["One", "Two"], &[]).await;
    let page = browser.open("/issues?state=all").await;
    let issue = page
        .issues()
        .into_iter()
        .find(|it| it.title == "One")
        .unwrap();
    let colleagues = browser.open(&address_of(&issue)).await;
    browser.submit(&colleagues, "Resolve now", &[]).await;

    let both = ["One", "Two"];
    let wrong = [("events", "none"), ("within", "3600")];
    let button = "Mute selected until that many";
    let refused = browser.act_on(&page, &both, button, &wrong).await;
    let right = [("events", "5"), ("within", "3600")];
    let done = browser.act_on(&refused, &both, button, &right).await;
    let expected = [
        "1 Issue was muted: Two",
        "1 Issue changed while you were looking at it, and was skipped: One",
    ];
    assert_eq!(results(&done), expected);
    assert_eq!(state(&browser.open(&address_of(&issue)).await), "Resolved");
}

#[tokio::test]
async fn mutes_that_began_together_end_together_when_their_time_has_come() {
    let (server, mut browser) = open_with(&["One", "Two"], &["Three"]).await;
    let page = browser.open("/issues?state=all").await;
    let all = ["One", "Two", "Three"];
    let until = [("until", "2030-01-01T06:00")];
    browser
        .act_on(&page, &all, "Mute selected until then", &until)
        .await;
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(6 * 60 * 60));
    for issue in page
        .issues()
        .iter()
        .filter(|it| all.contains(&it.title.as_str()))
    {
        let open = "class=\"issue-state\">Open<";
        let page = open_until_it_shows(&mut browser, &address_of(issue), open).await;
        let muted = "Muted until 1 Jan 2030, 06:00 UTC by Amira Khan";
        assert_eq!(history(&page), ["Mute ended", muted, "New Issue"]);
    }
}

#[tokio::test]
async fn only_contributors_and_above_select_issues_and_only_those_of_the_list() {
    let (mut server, mut owner) = open_with(&["One"], &["Two"]).await;
    let page = owner.open("/issues").await;
    let two = page
        .issues()
        .into_iter()
        .find(|it| it.title == "Two")
        .unwrap();
    // The list of a Project leaves those of others alone.
    let shop = owner.open("/projects/1/issues").await;
    let (action, fields) = shop.form("Resolve selected");
    let value = two.select.as_ref().unwrap().value.clone();
    let fields = fields.iter().map(|(name, value)| (&name[..], &value[..]));
    let fields: Vec<_> = fields.chain([("issue", &value[..])]).collect();
    let done = owner.post_all(&action, &fields).await;
    let id = value.split_once(':').unwrap().0;
    let expected = format!("1 Issue does not exist any more: Issue {id}");
    assert_eq!(results(&done), [expected]);
    assert_eq!(history(&owner.open(&address_of(&two)).await), ["New Issue"]);

    for (role, may) in [("viewer", false), ("contributor", true)] {
        server = server.stop().await.with_role(role).await.start().await;
        let mut browser = owner.on(&server);
        for (list, sent) in [("/issues", &page), ("/projects/1/issues", &shop)] {
            let opened = browser.open(list).await;
            assert_eq!(opened.offers("Resolve selected"), may, "{role}");
            assert!(opened.issues().iter().all(|it| it.select.is_some() == may));
            let acted = browser
                .act_on(sent, &["One"], "Resolve selected", &[])
                .await;
            assert_eq!(acted.status, if may { 200 } else { 403 }, "{role}");
        }
    }
}
