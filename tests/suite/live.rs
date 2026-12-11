//! Real SDKs in real applications, which send to Warder with their own transports. They need Docker,
//! and the network the first time, so they run only when asked:
//!
//! - `cargo test --locked live::check -- --ignored` checks how the SDKs take Warder's answers.
//! - `cargo test --locked live::record -- --ignored` records again what `captures` replays.
//!
//! With `SDK=node` before it, either does so for that folder of `tests/sdks` only.

use std::env;

use crate::support::{
    captures::{self, App, Captured, Step, items_of},
    live::{Exchange, Mode, Running, this_computer},
    people::set_up,
    sdk::{Sdk, create_project},
    server::TestServer,
};

/// Every application, or the one that was asked for.
fn apps() -> Vec<App> {
    let mut apps = captures::apps();
    if let Ok(name) = env::var("SDK") {
        apps.retain(|app| app.name == name);
        assert!(!apps.is_empty(), "there is no tests/sdks/{name}");
    }
    apps
}

fn requests(exchanges: &[Exchange]) -> Vec<Captured> {
    exchanges.iter().map(|it| it.request.clone()).collect()
}

/// Asks for everything that the SDK can send and Warder stores, but for an Event.
async fn take_logs_and_check_ins(app: &App, running: &mut Running) -> Vec<Exchange> {
    let mut exchanges = Vec::new();
    if app.sdk.logs {
        exchanges.extend(running.take(Step::Logs).await);
    }
    if app.sdk.check_ins {
        exchanges.extend(running.take(Step::CheckIns).await);
    }
    exchanges
}

#[tokio::test]
#[ignore = "needs Docker, and changes the captures"]
async fn record() {
    let this_computer = this_computer().await;
    for app in apps() {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        let mut plain = Running::start(&app, Mode::Plain, &sdk).await;
        let mut sent = plain.started();
        sent.extend(plain.take(Step::Event).await);
        sent.extend(take_logs_and_check_ins(&app, &mut plain).await);
        if app.sdk.largest_batch.is_some() {
            sent.extend(plain.take(Step::ManyLogs).await);
        }
        drop(plain);
        let mut everything = Running::start(&app, Mode::EverythingWithoutLimits, &sdk).await;
        sent.extend(everything.started());
        sent.extend(everything.take(Step::Stopped).await);

        let requests = requests(&sent);
        for request in &requests {
            let text = request.readable().await.to_lowercase();
            for name in &this_computer {
                assert!(!text.contains(name), "{}: {name} in {text}", app.name);
            }
        }
        app.check(&requests).await;
        app.save(&requests);
    }
}

mod check {
    use super::*;

    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn each_sdk_obeys_the_stop_list() {
        for app in apps() {
            let server = TestServer::start().await;
            let (mut browser, _) = set_up(&server).await;
            let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
            let mut running = Running::start(&app, Mode::Everything, &sdk).await;
            let mut first = running.started();
            first.extend(running.take(Step::Stopped).await);
            let limits = |it: &Exchange| it.answer.header("x-sentry-rate-limits").is_some();
            assert!(first.iter().any(limits), "{} was not told", app.name);

            let second = running.take(Step::Stopped).await;
            let items = items_of(&requests(&second), Step::Stopped).await;
            let kinds: Vec<_> = items.iter().map(|item| item.kind()).collect();
            let mut expected = vec!["event"];
            expected.extend(app.sdk.cannot_stop.iter().map(String::as_str));
            assert_eq!(kinds, expected, "{}", app.name);
            assert!(second.iter().all(|it| it.answer.status == 200));
        }
    }

    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn each_sdk_keeps_sending_the_rest_after_its_events_are_refused() {
        for app in apps() {
            let server = TestServer::start().await;
            let (mut browser, _) = set_up(&server).await;
            let settings = create_project(&mut browser, "Shop").await;
            let sdk = Sdk::new(&settings);
            let limit = [("rate_limit", "1")];
            browser.submit(&settings, "Save limit", &limit).await;
            let mut running = Running::start(&app, Mode::Plain, &sdk).await;

            let mut statuses = Vec::new();
            for _ in 0..3 {
                for it in running.take(Step::Event).await {
                    let items = it.request.items().await;
                    if items.iter().any(|item| item.kind() == "event") {
                        statuses.push(it.answer.status);
                    }
                }
            }
            assert_eq!(statuses, [200, 429], "{} sent a third", app.name);

            let rest = take_logs_and_check_ins(&app, &mut running).await;
            assert!(rest.iter().all(|it| it.answer.status == 200));
            let rest = requests(&rest);
            let logs = items_of(&rest, Step::Logs).await;
            assert_eq!(!logs.is_empty(), app.sdk.logs, "{}", app.name);
            let check_ins = items_of(&rest, Step::CheckIns).await;
            let expected = if app.sdk.check_ins { 2 } else { 0 };
            assert_eq!(check_ins.len(), expected, "{}", app.name);
        }
    }

    /// .NET counts each answer that names limits as a hit, and halves its sample rates every 10
    /// seconds while hits keep coming. So Warder names them only where a request carried what it
    /// stops. The application prints the lines of the SDK's own log about hits and sample rates.
    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn dotnet_keeps_its_sample_rates() {
        for app in apps().into_iter().filter(|app| app.name == "dotnet") {
            let server = TestServer::start().await;
            let (mut browser, _) = set_up(&server).await;
            let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
            let mut running = Running::start(&app, Mode::Everything, &sdk).await;
            let everything = [Step::Event, Step::Logs, Step::CheckIns, Step::Event];
            for step in everything {
                running.take(step).await;
            }
            assert_eq!(running.printed(), [""; 0], "{}", app.name);

            // The first that is stopped is a hit. The SDK cuts its rates at its next check, and puts
            // them back at the one after, as it is never told again.
            running.take(Step::Stopped).await;
            running.wait_until_printed("rate limit headers").await;
            running
                .wait_until_printed("increasing downsample level to 1.")
                .await;
            running
                .wait_until_printed("resetting downsample level")
                .await;
            for step in everything.into_iter().chain([Step::Stopped]) {
                running.take(step).await;
            }
            assert_eq!(running.printed(), [""; 0], "{}", app.name);
        }
    }

    #[tokio::test]
    #[ignore = "needs Docker"]
    async fn the_snippet_is_all_that_an_sdk_needs() {
        for app in apps() {
            let Some(language) = &app.sdk.snippet else {
                continue;
            };
            let server = TestServer::start().await;
            let (mut browser, _) = set_up(&server).await;
            let settings = create_project(&mut browser, "Shop").await;
            let snippet = settings.code_after(&format!("{language}</label>"));
            let sdk = Sdk::new(&settings);
            let mut running = Running::start(&app, Mode::Snippet(&snippet), &sdk).await;
            let mut sent = running.take(Step::Event).await;
            sent.extend(take_logs_and_check_ins(&app, &mut running).await);
            assert!(sent.iter().all(|it| it.answer.status == 200));
            let sent = requests(&sent);
            for (step, kind, is_sent) in [
                (Step::Event, "event", true),
                (Step::Logs, "log", app.sdk.logs),
                (Step::CheckIns, "check_in", app.sdk.check_ins),
            ] {
                let items = items_of(&sent, step).await;
                let found = items.iter().any(|item| item.kind() == kind);
                assert_eq!(found, is_sent, "{}: {kind}", app.name);
            }
        }
    }
}
