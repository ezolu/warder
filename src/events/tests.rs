//! What no page shows: that the lists of Issues use their indexes, and how long they take with many.

use std::{env, time::Duration};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{
    Issues, Listed, NewEvent, Search, State, Wanted,
    lifecycle::AWAITING_RELEASE,
    list::{BELOW, BELOW_WITH_LABEL, LAST_BEFORE, MOVED, MOVED_WITH_LABEL, NAMES},
    mutes::{FIRST_END, OVER},
    releases::HIGHEST,
    store,
};
use crate::{
    ManualClock,
    projects::Project,
    storage::{Envelope, Error, Storage},
};

const NOW: &str = "2030-01-01T00:00:00Z";

/// Two Projects, of which the first gets most of the Events.
async fn open() -> (TempDir, Storage, [Project; 2]) {
    let data_dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new(NOW.parse().unwrap()).clock();
    let storage = Storage::open(data_dir.path(), &clock).unwrap();
    let add = |main: &Transaction<'_>| {
        let sql = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
            INSERT INTO projects (id, organisation_id, name, created_at)
            VALUES (1, 1, 'Shop', 0), (2, 1, 'Till', 0)";
        Ok::<_, Error>(main.execute_batch(sql)?)
    };
    storage.write(add).await.unwrap();
    let projects = [(1, "Shop"), (2, "Till")].map(|(id, name)| Project {
        id,
        organisation_id: 1,
        name: name.to_owned(),
        rate_limit: None,
    });
    (data_dir, storage, projects)
}

#[tokio::test]
async fn every_query_of_a_list_has_an_index_in_its_order() {
    let (_data_dir, storage, _) = open().await;
    let check = |main: &Transaction<'_>| {
        let place = params![1, "open", 5, 5, 50];
        let with_label = params![1, "open", 5, 5, 50, 1];
        let queries: [(&str, &[&dyn rusqlite::ToSql], &str); 10] = [
            (BELOW, place, "COVERING INDEX issues_by_last_seen"),
            (MOVED, place, "COVERING INDEX issues_by_last_seen"),
            (
                BELOW_WITH_LABEL,
                with_label,
                "COVERING INDEX issues_by_label",
            ),
            (
                MOVED_WITH_LABEL,
                with_label,
                "COVERING INDEX issues_by_label",
            ),
            (LAST_BEFORE, params![1, 5], "COVERING INDEX events_of_issue"),
            (
                NAMES,
                params![1, "environment", 5],
                "INDEX event_names_by_age",
            ),
            (HIGHEST, params![1, 5], "INDEX releases_in_order"),
            (
                AWAITING_RELEASE,
                params![1],
                "INDEX issues_awaiting_release",
            ),
            (FIRST_END, params![], "INDEX mutes_by_end"),
            (OVER, params![1, 5], "INDEX mutes_by_end"),
        ];
        for (sql, values, index) in queries {
            let mut query = main.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let steps = query.query_map(values, |row| row.get::<_, String>(3))?;
            let steps: Vec<_> = steps.collect::<Result<_, _>>()?;
            // Nothing is sorted, and no table is read from its start to its end.
            assert_eq!(steps.len(), 1, "{sql}: {steps:?}");
            assert!(steps[0].starts_with("SEARCH"), "{sql}: {steps:?}");
            assert!(steps[0].contains(index), "{sql}: {steps:?}");
        }
        Ok::<_, Error>(())
    };
    storage.read(check).await.unwrap();
}

/// Looks random, and is always the same.
fn mixed(number: u64, salt: u64) -> u64 {
    let mixed = (number ^ salt << 40).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mixed = (mixed ^ mixed >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let mixed = (mixed ^ mixed >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ mixed >> 31
}

/// An Event of the Issue with this number, with the Tags that SDKs give one.
fn event(number: u64, issue: u64) -> Value {
    let pick = |count: u64, salt: u64| mixed(number, salt) % count;
    let region = ["eu-west", "eu-north", "us-east"][pick(3, 1) as usize];
    let plan = ["free", "pro", "team"][pick(3, 5) as usize];
    let mut event = json!({
        "fingerprint": [issue.to_string()],
        "release": format!("shop@4.18.{}", number / 20_000),
        "environment": if pick(4, 2) == 0 { "staging" } else { "production" },
        "server_name": format!("web-{}.example.com", pick(8, 3)),
        "transaction": format!("/cart_{}/{{id}}", issue % 500),
        "user": { "id": pick(50_000, 4).to_string() },
        "tags": {
            "plan": plan,
            "region": region,
            "feature": format!("feature-{}", issue % 48),
            "request_id": format!("{number:032x}"),
        },
        "request": { "url": format!("https://www.example.com/cart/{}", pick(1_000_000, 6)) },
        "contexts": {
            "os": { "name": "Linux", "version": "6.12" },
            "browser": { "name": "Chrome", "version": pick(12, 7).to_string() },
        },
        "exception": { "values": [{
            "type": format!("Error{}", issue % 14),
            "value": format!("stock {} did not answer within {} ms", issue, pick(100_000, 8)),
        }] },
    });
    // True of many Events, but never together.
    let half = if number.is_multiple_of(2) {
        "even"
    } else {
        "odd"
    };
    event["tags"]["half"] = half.into();
    event["tags"][half] = "yes".into();
    if issue % 10_000 == 77 {
        event["tags"]["rare"] = "yes".into();
    }
    if issue % 200 == 77 {
        event["tags"]["some"] = "yes".into();
    }
    event
}

fn new_event(number: u64, issue: u64, at: Timestamp) -> NewEvent {
    let envelope = Envelope {
        organisation_id: 1,
        project_id: if issue % 8 == 7 { 2 } else { 1 },
        received_at: at,
        event_id: None,
        items: Vec::new(),
    };
    let id = u128::from(number).to_be_bytes();
    NewEvent::new(0, &envelope, id, &event(number, issue))
}

/// Fills a database as if 90 days had gone by, and prints how long each kind of list takes. `ISSUES` and `EVENTS`
/// change how many there are. Run it with `--release --ignored --nocapture`.
#[tokio::test]
#[ignore = "takes minutes, and gigabytes of disk"]
async fn lists_stay_quick_with_many_issues_and_events() {
    let setting = |name, usual: u64| env::var(name).map_or(usual, |it| it.parse().unwrap());
    let (issues, events) = (setting("ISSUES", 50_000), setting("EVENTS", 500_000));
    let (data_dir, storage, projects) = open().await;
    let end: Timestamp = NOW.parse().unwrap();
    let mut number = 0;
    while number < events {
        let batch: Vec<_> = (number..events.min(number + 1000))
            .map(|number| {
                // A fifth are of one Issue and a fifth of 50. The rest are spread over all.
                let issue = match number % 5 {
                    0 => 0,
                    1 => number / 5 % 50,
                    _ => mixed(number, 0) % issues,
                };
                let left = 90 * 24 * 60 * 60 * (events - number) / events;
                new_event(number, issue, end - SignedDuration::from_secs(left as i64))
            })
            .collect();
        number += batch.len() as u64;
        let storing = storage.write(move |main| store(main, &batch, end));
        storing.await.unwrap();
    }
    let size = data_dir.path().join("warder.sqlite3").metadata().unwrap();
    println!(
        "{issues} Issues, {events} Events, {} MB",
        size.len() / 1024 / 1024
    );

    let lists = Issues::new(storage.clone(), ManualClock::new(end).clock());
    let mut longest = Duration::ZERO;
    let add_labels = |main: &Transaction<'_>| {
        let sql = "INSERT INTO labels (id, organisation_id, name, folded)
            VALUES (1, 1, 'Often', 'often'), (2, 1, 'Seldom', 'seldom');
            INSERT INTO issue_labels
            SELECT issues.id, labels.id, 1, project_id, state, last_seen_at, last_event
            FROM issues JOIN labels ON issues.id % iif(labels.id = 1, 3, 1000) = 0";
        Ok::<_, Error>(main.execute_batch(sql)?)
    };
    storage.write(add_labels).await.unwrap();
    for (name, text, label) in [
        ("no search", "", None),
        ("nearly every Issue", "environment:production", None),
        (
            "two common Tags",
            "environment:production region:eu-west",
            None,
        ),
        ("a common phrase", "\"did not answer within\"", None),
        ("1 in 14, and a Tag", "Error3 plan:pro", None),
        ("1 in 200", "some:yes", None),
        ("1 in 10,000", "rare:yes", None),
        (
            "one Event",
            "request_id:00000000000000000000000000001234",
            None,
        ),
        ("nothing", "region:mars", None),
        ("common, never together", "half:even odd:yes", None),
        ("a Label on 1 in 3", "", Some(1)),
        ("and nearly every Issue", "environment:production", Some(1)),
        ("and 1 in 200", "some:yes", Some(1)),
        ("a Label on 1 in 1,000", "", Some(2)),
        ("and nearly every Issue", "environment:production", Some(2)),
        ("and nothing", "region:mars", Some(2)),
    ] {
        for projects in [&projects[..], &projects[..1]] {
            let mut after = None;
            let mut times = Vec::new();
            let mut pages = 0;
            let mut found = 0;
            loop {
                let wanted = Wanted {
                    state: Some(State::Open),
                    label,
                    search: Search::parse(text).unwrap(),
                    after,
                };
                #[expect(clippy::disallowed_methods, reason = "it measures real time")]
                let started = std::time::Instant::now();
                let Listed { issues, rest, .. } = lists.list(projects, wanted).await.unwrap();
                times.push(started.elapsed());
                pages += 1;
                found += issues.len();
                after = rest;
                if rest.is_none() {
                    break;
                }
            }
            let first = times[0];
            times.sort_unstable();
            let slowest = times[times.len() - 1];
            longest = longest.max(slowest);
            println!(
                "{name:24} {} Projects: {found:6} Issues on {pages:4} pages; first {first:9.2?}, \
                median {:9.2?}, slowest {slowest:9.2?}",
                projects.len(),
                times[times.len() / 2],
            );
        }
    }

    // Someone opens a page, and goes on to the next after many more Events.
    let unsearched = |after| Wanted {
        state: Some(State::Open),
        label: None,
        search: Search::default(),
        after,
    };
    let page = lists.list(&projects, unsearched(None)).await.unwrap();
    let more = (events..events + events / 10).map(|number| {
        let issue = if number.is_multiple_of(2) {
            0
        } else {
            number % issues
        };
        new_event(number, issue, end)
    });
    let more: Vec<_> = more.collect();
    let storing = storage.write(move |main| store(main, &more, end));
    storing.await.unwrap();
    #[expect(clippy::disallowed_methods, reason = "it measures real time")]
    let started = std::time::Instant::now();
    let next = lists.list(&projects, unsearched(page.rest)).await.unwrap();
    let took = started.elapsed();
    assert_eq!(next.issues.len(), page.issues.len());
    println!(
        "the next page after {} more Events: {took:.2?}",
        events / 10
    );
    storage.close().await;
    longest = longest.max(took);
    assert!(longest < Duration::from_secs(1), "{longest:?}");
}
