//! A server that takes the data directory over from the one that runs on it, as ONCE starts a new version beside the
//! old one and only then stops that. Through the built binary, as each is a process of its own.

use reqwest::Client;

use crate::support::{
    browser::Browser,
    people::set_up_in,
    process::WarderProcess,
    sdk::{create_project, open_until_it_shows},
};

const TAKE_OVER: [(&str, &str); 1] = [("TAKE_OVER", "true")];

/// Whether anything answers at `url`.
async fn answers(url: String) -> bool {
    Client::new().get(url).send().await.is_ok()
}

#[tokio::test]
async fn the_running_server_hands_over_and_takes_it_back_if_the_new_one_stops_first() {
    let data_dir = tempfile::tempdir().unwrap();
    let mut old = WarderProcess::start_with(data_dir.path(), &TAKE_OVER);
    let browser = Browser::at(old.url(""), old.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    create_project(&mut browser, "Checkout").await;
    let was_at = old.url("/up");

    // It starts only once the old one has handed over, which then takes no requests.
    let new = WarderProcess::start_with(data_dir.path(), &TAKE_OVER);
    old.until_logged("handed over");
    assert!(!answers(was_at).await);
    let mut on_new = browser.moved_to(new.url(""), new.url(""));
    open_until_it_shows(&mut on_new, "/projects", "Checkout").await;

    // The new one stops before it is in use, as when it fails to start well: the old one goes on.
    let stopped = new.kill();
    assert!(!stopped.status.success());
    old.until_logged_times("listening", 2);
    let mut on_old = browser.moved_to(old.url(""), old.url(""));
    open_until_it_shows(&mut on_old, "/projects", "Checkout").await;

    // And it is asked to stop as before.
    let exited = old.stop();
    assert!(exited.status.success(), "{}", exited.status);
}

#[tokio::test]
async fn a_server_that_handed_over_stops_when_asked_while_it_waits() {
    let data_dir = tempfile::tempdir().unwrap();
    let mut old = WarderProcess::start_with(data_dir.path(), &TAKE_OVER);
    let new = WarderProcess::start_with(data_dir.path(), &TAKE_OVER);
    old.until_logged("handed over");

    let exited = old.stop();
    assert!(exited.status.success(), "{}", exited.status);
    assert!(answers(new.url("/up")).await);
}
