//! What real SDKs sent, sent again. `live` records it.

use serde_json::{Value, json};

use crate::support::{
    captures::{ENVIRONMENT, RELEASE, Step, apps},
    people::set_up,
    sdk::{Sdk, create_project, open_until_it_shows},
    server::TestServer,
};

#[tokio::test]
async fn the_captures_hold_what_they_should_and_nothing_personal() {
    for app in apps() {
        app.check(&app.captures()).await;
    }
}

#[tokio::test]
async fn the_events_of_real_sdks_become_issues() {
    for app in apps() {
        for step in [Step::Event, Step::Stopped] {
            let server = TestServer::start().await;
            let (mut browser, _) = set_up(&server).await;
            let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
            for request in app.captures().iter().filter(|it| it.step == step) {
                assert_eq!(request.send(&sdk).await.status, 200, "{}", app.name);
            }
            let address = "/projects/1/issues/1";
            let issue = open_until_it_shows(&mut browser, address, "Event id").await;
            issue.shows(&format!("<h1>{}</h1>", app.sdk.title));
            issue.shows(&format!("<dt>Release</dt><dd>{RELEASE}</dd>"));
            issue.shows(&format!("<dt>Environment</dt><dd>{ENVIRONMENT}</dd>"));
            issue.shows("<dt>plan</dt><dd>pro</dd>");
            issue.shows("<dt>user</dt><dd>42</dd>");
        }
    }
}

#[tokio::test]
async fn real_sdks_are_told_to_stop_only_what_warder_does_not_store() {
    for app in apps() {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        for request in app.captures() {
            let answer = request.send(&sdk).await;
            let items = request.items().await;
            let kinds: Vec<_> = items.iter().map(|item| item.kind()).collect();
            let what = format!("{}: {kinds:?}: {answer:?}", app.name);
            assert_eq!(answer.status, 200, "{what}");
            let is_told = answer.header("x-sentry-rate-limits").is_some();
            assert_eq!(is_told, !items.iter().all(|it| it.is_wanted()), "{what}");
            // PHP says the id only there, and Rust with dashes.
            let header = request.header().await;
            let id = header["event_id"].as_str().map(|id| id.replace('-', ""));
            let id = id.filter(|_| kinds.contains(&"event"));
            let body: Value = serde_json::from_str(&answer.body).unwrap();
            assert_eq!(
                body,
                id.map_or(json!({}), |id| json!({ "id": id })),
                "{what}"
            );
        }
    }
}
