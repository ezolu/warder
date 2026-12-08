//! The Stream view, which shows Logs as they arrive. `Live` stands for its script.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpSocket, TcpStream},
};

use crate::support::{
    browser::{Browser, ListedLog, Live, Page},
    get,
    people::{PASSWORD, set_up},
    process::recovery_link,
    sdk::{Sdk, create_project, log, until_processed},
    server::TestServer,
    soon,
};

/// Noon, in seconds after the server's start. What is sent then goes into one file.
const NOON: f64 = 12.0 * 60.0 * 60.0;

/// The time from one message with new Logs to the next.
const BETWEEN: Duration = Duration::from_millis(500);

/// A server at noon with one Project.
async fn start() -> (TestServer, Browser, Sdk) {
    let server = TestServer::start().await;
    server.clock.advance(Duration::from_secs_f64(NOON));
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    (server, browser, sdk)
}

/// As "12:00:00.000 Paid".
fn shown(logs: Vec<ListedLog>) -> Vec<String> {
    let logs = logs.into_iter();
    logs.map(|log| format!("{} {}", log.time, log.message))
        .collect()
}

/// `count` Logs, "Order 1" and so on, a millisecond after each other and the last just now.
fn burst(count: usize) -> Vec<Value> {
    let time = |number| NOON - (count - number) as f64 / 1000.0;
    (1..=count)
        .map(|number| log(time(number), &format!("Order {number}")))
        .collect()
}

/// Opens the stream that searches for `search`, and returns it once it has had the newest Logs. From then on,
/// each Log comes once. `number` is for [`until_processed`].
async fn watch(browser: &mut Browser, sdk: &Sdk, search: &str, number: usize) -> Live {
    // Without any, there would be no first message.
    let earlier = log(NOON - 60.0, &format!("Earlier {number} {search}"));
    sdk.log(&[earlier]).await;
    until_processed(browser, sdk, number).await;
    let page = browser
        .open(&format!("/projects/1/logs?view=stream&q={search}"))
        .await;
    let mut live = browser.watch(&page).await;
    live.next().await.unwrap();
    live
}

/// Sends a Log that the stream gets at once. The next ones have to wait.
async fn see_one(sdk: &Sdk, live: &mut Live) {
    sdk.log(&[log(NOON, "Opened")]).await;
    assert_eq!(live.next().await.unwrap().messages(), ["Opened"]);
}

async fn stream(browser: &mut Browser) -> Page {
    let page = browser.open("/projects/1/logs?view=stream").await;
    page.shows("<h1>Shop Logs</h1>");
    page
}

#[tokio::test]
async fn new_logs_that_match_the_search_show_as_they_arrive() {
    let (_server, mut browser, shop) = start().await;
    let logs = [
        log(NOON - 2.0, "Order 1 paid"),
        log(NOON - 1.0, "Order 1 lost"),
    ];
    shop.log(&logs).await;
    until_processed(&mut browser, &shop, 1).await;
    let list = browser.open("/projects/1/logs?q=paid+OR+packed").await;

    let stream = browser.open(&list.link("Stream").unwrap()).await;
    assert_eq!(shown(stream.logs()), ["11:59:58.000 Order 1 paid"]);
    let mut live = browser.watch(&stream).await;
    // What came while the page was on its way would be there too.
    let newest = live.next().await.unwrap();
    assert_eq!(shown(newest.logs()), ["11:59:58.000 Order 1 paid"]);

    let logs = [
        // One is late, and one too late for the last hour.
        log(NOON - 30.0, "Order 2 packed"),
        log(NOON - 3601.0, "Order 0 packed"),
        log(NOON, "Order 2 lost"),
        log(NOON, "Order 2 \"paid\"\r\n\n<b>"),
    ];
    shop.log(&logs).await;
    let new = live.next().await.unwrap();
    let expected = [
        "12:00:00.000 Order 2 \"paid\"\r\n\n<b>",
        "11:59:30.000 Order 2 packed",
    ];
    assert_eq!(shown(new.logs()), expected);
    assert_eq!(new.note, None);
    let opened = browser.open(&new.logs()[1].link).await;
    opened.shows("<code>Order 2 packed</code>");
    opened.shows("/projects/1/logs?q=paid+OR+packed&#38;view=stream\"");
}

#[tokio::test]
async fn the_stream_of_all_projects_has_new_ones_too_and_that_of_one_has_no_other() {
    let (server, mut browser, shop) = start().await;
    let mut one = watch(&mut browser, &shop, "", 1).await;
    let all = browser.open("/logs?view=stream").await;
    let mut all = browser.watch(&all).await;
    all.next().await.unwrap();

    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    stock.log(&[log(NOON, "Counted")]).await;
    let new = all.next().await.unwrap().logs();
    assert_eq!(
        (&new[0].project[..], &new[0].message[..]),
        ("Stock", "Counted")
    );
    shop.log(&[log(NOON, "Paid")]).await;
    assert_eq!(one.next().await.unwrap().messages(), ["Paid"]);
    server.clock.advance(BETWEEN);
    let new = all.next().await.unwrap().logs();
    assert_eq!((&new[0].project[..], &new[0].message[..]), ("Shop", "Paid"));
}

#[tokio::test]
async fn a_burst_comes_as_one_message_with_the_newest_and_says_that_some_were_left_out() {
    let (server, mut browser, shop) = start().await;
    let mut lost = watch(&mut browser, &shop, "lost", 1).await;
    let mut live = watch(&mut browser, &shop, "", 2).await;
    see_one(&shop, &mut live).await;

    let logs = burst(1000);
    for batch in logs.chunks(100) {
        shop.log(batch).await;
    }
    shop.log(&[log(NOON - 0.5, "One was lost")]).await;
    until_processed(&mut browser, &shop, 3).await;
    server.clock.advance(BETWEEN);
    // Only one of all these matches, and nothing is missing.
    let new = lost.next().await.unwrap();
    assert_eq!(
        (new.messages(), new.note),
        (vec!["One was lost".to_owned()], None)
    );

    let new = live.next().await.unwrap();
    let expected: Vec<_> = (901..=1000).rev().map(|it| format!("Order {it}")).collect();
    assert_eq!(new.messages(), expected);
    let note = "Many Logs arrived at 12:00:00 UTC, and some were left out here.";
    assert_eq!(new.note.as_deref(), Some(note));
    assert!(!new.note_if_new);

    // It goes on with what comes next.
    shop.log(&[log(NOON, "Closed")]).await;
    until_processed(&mut browser, &shop, 4).await;
    server.clock.advance(BETWEEN);
    let new = live.next().await.unwrap();
    assert_eq!(
        (new.messages(), new.note),
        (vec!["Closed".to_owned()], None)
    );
}

#[tokio::test]
async fn of_more_logs_than_can_wait_the_first_may_have_been_left_out() {
    let (server, mut browser, shop) = start().await;
    let mut live = watch(&mut browser, &shop, "opened+OR+found", 1).await;
    see_one(&shop, &mut live).await;

    for number in 0..6 {
        let mut logs = burst(999);
        // The same batch would be stored once.
        logs.push(log(NOON, &format!("Batch {number}")));
        shop.log(&logs).await;
    }
    shop.log(&[log(NOON, "Found")]).await;
    until_processed(&mut browser, &shop, 2).await;
    server.clock.advance(BETWEEN);
    let new = live.next().await.unwrap();
    assert_eq!(new.messages(), ["Found"]);
    let note = "Many Logs arrived at 12:00:00 UTC, and some may have been left out here.";
    assert_eq!(new.note.as_deref(), Some(note));
}

/// This is also what happens after a pause, as the script closes the connection for that.
#[tokio::test]
async fn whoever_comes_back_gets_the_newest_and_learns_whether_some_are_missing_between() {
    let (_server, mut browser, shop) = start().await;
    drop(watch(&mut browser, &shop, "", 1).await);
    let page = stream(&mut browser).await;

    shop.log(&burst(50)).await;
    until_processed(&mut browser, &shop, 2).await;
    let newest = browser.watch(&page).await.next().await.unwrap();
    assert_eq!((newest.logs().len(), newest.note), (51, None));

    shop.log(&burst(200)).await;
    until_processed(&mut browser, &shop, 3).await;
    let newest = browser.watch(&page).await.next().await.unwrap();
    assert_eq!(newest.logs().len(), 100);
    let note = "Some Logs from before 1 Jan 2030, 12:00:00 UTC are missing here.";
    assert_eq!(newest.note.as_deref(), Some(note));
    assert!(newest.note_if_new);
}

#[tokio::test]
async fn the_stream_ends_when_the_person_signs_out() {
    let (_server, mut browser, shop) = start().await;
    let mut live = watch(&mut browser, &shop, "", 1).await;
    see_one(&shop, &mut live).await;
    let page = stream(&mut browser).await;
    let before = browser.clone();

    browser.submit(&page, "Sign out", &[]).await;
    // Nothing has to arrive for that.
    assert!(live.next().await.is_none());
    let again = before.request_live(&page.live().unwrap()).await;
    assert_eq!(again.status(), 303);
}

#[tokio::test]
async fn the_stream_ends_with_the_session() {
    let (server, mut browser, _) = start().await;
    let page = stream(&mut browser).await;

    // A new password ends all sessions of the User.
    let mut live = browser.watch(&page).await;
    let link = recovery_link(server.data_dir(), "amira@example.com").await;
    let link = link.strip_prefix(server.origin()).unwrap();
    let mut other = Browser::new(&server);
    let password = other.open(link).await;
    let fields = [("password", PASSWORD)];
    other.submit(&password, "Set password", &fields).await;
    assert!(live.next().await.is_none());

    // Someone else who signs in or out does not matter.
    let page = stream(&mut other).await;
    let mut live = other.watch(&page).await;
    let mut third = Browser::new(&server);
    let sign_in = third.open("/sign-in").await;
    let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
    let dashboard = third.submit(&sign_in, "Sign in", &fields).await;
    third.submit(&dashboard, "Sign out", &[]).await;
    server.clock.advance(Duration::from_secs(40));
    assert_eq!(live.next_event().await.unwrap(), ":");
    let week = Duration::from_secs(7 * 24 * 60 * 60);
    server.clock.advance(week);
    assert!(live.next().await.is_none());
}

/// No page can change that yet, so the test does it behind Warder's back. Nobody tells the stream.
#[tokio::test]
async fn who_is_no_longer_a_member_or_has_another_role_gets_no_more_logs() {
    for change in [
        "UPDATE members SET role = 'viewer'",
        "DELETE FROM members",
        "DELETE FROM sessions",
    ] {
        let (server, mut browser, shop) = start().await;
        let mut live = watch(&mut browser, &shop, "", 1).await;
        see_one(&shop, &mut live).await;
        let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
        main.execute(change, []).unwrap();

        shop.log(&[log(NOON, "Secret")]).await;
        soon(async {
            // Until it has arrived, and the time for the next message has come.
            loop {
                server.clock.advance(BETWEEN);
                let next = tokio::time::timeout(Duration::from_millis(20), live.next_event());
                match next.await {
                    Ok(None) => break,
                    Ok(Some(event)) => assert_eq!(event, ":", "{change}"),
                    Err(_) => {}
                }
            }
        })
        .await;
    }
}

#[tokio::test]
async fn an_open_stream_does_not_hold_up_a_stop() {
    let (server, mut browser, _) = start().await;
    let page = stream(&mut browser).await;
    let mut live = browser.watch(&page).await;
    // Time stands still, so nothing would end it after 5 seconds.
    server.stop().await;
    assert!(live.next().await.is_none());
}

/// Opens the stream in `page` as a browser that then reads nothing, and returns once Warder cannot send it more.
async fn stall(server: &TestServer, browser: &mut Browser, page: &Page, shop: &Sdk) -> TcpStream {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let mut connection = socket.connect(server.address()).await.unwrap();
    let head = format!(
        "GET {} HTTP/1.1\r\nhost: localhost\r\ncookie: {}\r\n\r\n",
        page.live().unwrap(),
        browser.cookie_header()
    );
    connection.write_all(head.as_bytes()).await.unwrap();
    connection.readable().await.unwrap();
    // The system takes some for it, and says nothing about how much.
    let text = "é".repeat(500);
    // Not so many that the minute is over after which it is cut off.
    for number in 0..100 {
        let now = server.clock.now().as_second() as f64 - crate::support::sdk::START;
        let logs: Vec<_> = (0..100)
            .map(|it| log(now, &format!("{number}.{it} {text}")))
            .collect();
        shop.log(&logs).await;
        until_processed(browser, shop, 1000 + number).await;
        server.clock.advance(BETWEEN);
    }
    connection
}

#[tokio::test]
async fn a_reader_that_is_too_slow_holds_up_neither_others_nor_a_stop() {
    let (server, mut browser, shop) = start().await;
    let page = stream(&mut browser).await;
    let _stalled = stall(&server, &mut browser, &page, &shop).await;

    let mut live = browser.watch(&page).await;
    assert_eq!(live.next().await.unwrap().logs().len(), 100);
    // Time stands still, so nothing would end it after 5 seconds.
    server.stop().await;
}

#[tokio::test]
async fn a_reader_that_takes_nothing_for_a_minute_is_cut_off() {
    let (server, mut browser, shop) = start().await;
    let page = stream(&mut browser).await;
    let mut stalled = stall(&server, &mut browser, &page, &shop).await;
    server.clock.advance(Duration::from_secs(60));
    // It ends in the middle of a message, after what the system had taken.
    let mut received = Vec::new();
    let end = soon(stalled.read_to_end(&mut received)).await;
    assert!(end.is_err() || !received.ends_with(b"\r\n0\r\n\r\n"));
    assert!(received.len() < 10 * 1024 * 1024, "{}", received.len());
}

#[tokio::test]
async fn a_stream_without_logs_only_gives_a_sign_of_life() {
    let (server, mut browser, _) = start().await;
    assert_eq!(server.clock.deadlines(), []);
    let page = stream(&mut browser).await;
    let mut live = browser.watch(&page).await;
    for _ in 0..3 {
        // While it sends, it also waits for that.
        let silence = server.clock.now() + Duration::from_secs(40);
        let is_quiet = async {
            while server.clock.deadlines().first() != Some(&silence) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        soon(is_quiet).await;
        server.clock.advance(Duration::from_secs(40));
        assert_eq!(live.next_event().await.unwrap(), ":");
    }
    drop(live);
    let nothing_is_due = async {
        while !server.clock.deadlines().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    soon(nothing_is_due).await;
}

#[tokio::test]
async fn only_so_many_can_watch_until_others_leave() {
    let (_server, mut browser, shop) = start().await;
    let page = stream(&mut browser).await;
    let mut all = Vec::new();
    for _ in 0..50 {
        all.push(browser.watch(&page).await);
    }
    let address = page.live().unwrap();
    assert_eq!(browser.request_live(&address).await.status(), 503);
    all.pop();
    let one_more = async {
        while browser.request_live(&address).await.status() != 200 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    soon(one_more).await;
    shop.log(&[log(NOON, "Paid")]).await;
    for live in &mut all {
        assert_eq!(live.next().await.unwrap().messages(), ["Paid"]);
    }
}

#[tokio::test]
async fn without_the_script_the_page_shows_the_newest_logs_and_can_be_reloaded() {
    let (server, mut browser, shop) = start().await;
    let empty = stream(&mut browser).await;
    empty.shows("No Logs in the last hour");
    empty.shows("Reload the page to see newer Logs.");

    shop.log(&burst(150)).await;
    until_processed(&mut browser, &shop, 1).await;
    let page = browser.open(&empty.link("Reload").unwrap()).await;
    let logs = page.logs();
    assert_eq!((logs.len(), &logs[0].message[..]), (100, "Order 150"));

    // The one script, from Warder itself.
    let tags = page.tags();
    let scripts: Vec<_> = tags.iter().filter(|tag| tag.name == "script").collect();
    assert_eq!(scripts.len(), 1);
    let script = get(server.url(&scripts[0].attributes["src"])).await;
    let media_type = &script.headers()["content-type"];
    assert_eq!(media_type, "text/javascript; charset=utf-8");

    let searched = browser
        .submit(&page, "Search", &[("q", "\"Order 7\"")])
        .await;
    assert_eq!(searched.logs().len(), 1);
    assert!(searched.live().is_some());
}

#[tokio::test]
async fn dates_that_are_over_have_no_new_logs() {
    let (_server, mut browser, shop) = start().await;
    shop.log(&[log(NOON - 7200.0, "Paid")]).await;
    until_processed(&mut browser, &shop, 1).await;
    let page = stream(&mut browser).await;
    let fields = [("from", "2030-01-01T09:00"), ("until", "2030-01-01T11:00")];
    let page = browser.submit(&page, "Use these dates", &fields).await;
    assert_eq!(shown(page.logs()), ["10:00:00.000 Paid"]);
    page.shows("These dates are over, so no new Logs show here.");
    assert_eq!(page.live(), None);
    assert!(!page.html.contains("<script"));
    let query = page.address.split_once('?').unwrap().1;
    let address = format!("/projects/1/logs/live?{query}");
    assert_eq!(browser.request_live(&address).await.status(), 404);
}
