//! Whether Warder itself is well: the page that tells the Operator, the warning on the Dashboard, and `/up`, which an
//! outside check asks.

use std::time::Duration;

use jiff::Timestamp;
use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    browser::{Browser, Page},
    get,
    people::{join, set_up},
    process::command,
    sdk::{Sdk, create_project, envelope, event_id, log, open_until_it_shows},
    server::TestServer,
    soon,
};

const SECOND: Duration = Duration::from_secs(1);

/// What `/up` answers: its status and its body.
async fn up(server: &TestServer) -> (u16, String) {
    let answer = get(server.url("/up")).await;
    let status = answer.status().as_u16();
    (status, answer.text().await.unwrap())
}

/// Asks `/up` until it answers `status`.
async fn until_up_answers(server: &TestServer, status: u16) -> String {
    let answers = async {
        loop {
            let (answered, body) = up(server).await;
            if answered == status {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(answers).await
}

/// Waits until the server sleeps until `time`.
async fn until_it_sleeps_until(server: &TestServer, time: Timestamp) {
    let sleeps = async {
        while !server.clock.deadlines().contains(&time) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(sleeps).await;
}

#[tokio::test]
async fn up_fails_once_nothing_left_the_backlog_for_a_minute_and_recovers_by_itself() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    assert_eq!(up(&server).await, (200, "ok\n".to_owned()));
    // The command says the same, through the socket, for an Operator on the server.
    let status = command(server.data_dir(), &["status"], &[]).await;
    assert!(status.status.success(), "{status:?}");
    assert_eq!(status.stdout, b"Warder runs, and processing gets on.\n");
    server.break_disk();
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;

    // Storing is tried again every 10 seconds, and fails each time.
    for _ in 0..5 {
        soon(server.clock.next_deadline()).await;
        server.clock.advance(10 * SECOND);
        assert_eq!(up(&server).await.0, 200);
    }
    soon(server.clock.next_deadline()).await;
    server.clock.advance(9 * SECOND);
    assert_eq!(up(&server).await.0, 200);
    server.clock.advance(SECOND);
    let body = until_up_answers(&server, 503).await;
    assert_eq!(body, "stuck\n");
    let status = command(server.data_dir(), &["status"], &[]).await;
    assert_eq!(status.status.code(), Some(1), "{status:?}");
    assert_eq!(
        str::from_utf8(&status.stderr).unwrap(),
        "error: processing is stuck: nothing has left the Backlog for a minute. Self-health says more\n"
    );

    // Once it has failed again, and waits to try once more.
    until_it_sleeps_until(&server, server.clock.now() + 10 * SECOND).await;
    server.mend_disk();
    server.clock.advance(10 * SECOND);
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    assert_eq!(until_up_answers(&server, 200).await, "ok\n");
}

#[tokio::test]
async fn the_status_of_a_server_that_does_not_run_is_that() {
    let server = TestServer::start().await;
    let stopped = server.stop().await;
    let status = command(stopped.data_dir(), &["status"], &[]).await;
    assert_eq!(status.status.code(), Some(1), "{status:?}");
    let said = str::from_utf8(&status.stderr).unwrap();
    assert_eq!(
        said,
        format!(
            "error: no server runs on {}\n",
            stopped.data_dir().display()
        )
    );
}

#[tokio::test]
async fn what_waited_while_warder_did_not_run_counts_from_its_start() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    server.break_disk();
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    soon(server.clock.next_deadline()).await;
    let stopped = server.stop().await;
    stopped.clock.advance(10 * 60 * SECOND);

    let server = stopped.start().await;
    assert_eq!(up(&server).await.0, 200);
    for _ in 0..6 {
        soon(server.clock.next_deadline()).await;
        server.clock.advance(10 * SECOND);
    }
    until_up_answers(&server, 503).await;
}

/// Opens Self-health through its tab, as only an Operator can.
pub async fn open_self_health(browser: &mut Browser) -> Page {
    let members = browser.open("/members").await;
    let link = members.link("Self-health").expect("a tab for Self-health");
    let page = browser.open(&link).await;
    page.shows("<h1>Self-health</h1>");
    page
}

/// Opens Self-health until the section `title` says `text`.
pub async fn until_it_says(browser: &mut Browser, title: &str, text: &str) -> Page {
    let says = async {
        loop {
            let page = open_self_health(browser).await;
            if section(&page, title).contains(text) {
                return page;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(says).await
}

/// What a section of `page` says below its heading and what explains it, which must be there.
#[track_caller]
pub fn section(page: &Page, title: &str) -> String {
    let all = page.section(title);
    let all = all.unwrap_or_else(|| panic!("no {title:?} in {}", page.html));
    let (_, below) = page.html.split_once(&format!(">{title}</h2>")).unwrap();
    let (heading, _) = below.split_once("</div>").unwrap();
    let explained = Page::text_of(heading);
    all.strip_prefix(&explained).unwrap().trim().to_owned()
}

#[tokio::test]
async fn an_operator_sees_how_processing_gets_on_and_what_was_taken_and_refused() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let settings = create_project(&mut owner, "Checkout").await;
    let settings = owner
        .submit(&settings, "Save limit", &[("rate_limit", "1")])
        .await;
    let sdk = Sdk::new(&settings);
    let mut admin = join(&server, &mut owner, ("Ben", "ben@example.com"), "admin").await;
    let health = open_self_health(&mut owner).await;
    assert_eq!(
        section(&health, "Processing"),
        "State Up to date. Nothing waits. Backlog 0 bytes of 256 MB, and 0 bytes of 32 MB for Check-ins. \
        Waited longest Nothing. Taken in the last minute 0 Events, 0 Logs and 0 Check-ins."
    );
    assert_eq!(
        section(&health, "Refused in the last 24 hours"),
        "Nothing was refused."
    );
    assert!(
        !owner
            .open("/")
            .await
            .html
            .contains("Self-health needs attention")
    );

    server.break_disk();
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    sdk.log(&[log(0.0, "Paid"), log(0.0, "Shipped")]).await;
    // Once storing has failed, and waits to be tried again. Nothing else waits for a time yet: what is refused starts the
    // timer that saves its count, for the same time.
    until_it_sleeps_until(&server, server.clock.now() + 10 * SECOND).await;
    let refused = sdk
        .send(envelope(&event_id(2), &json!({ "message": "Again" })))
        .await;
    assert_eq!(refused.status, 429);
    let health = open_self_health(&mut owner).await;
    let processing = section(&health, "Processing");
    assert!(
        processing.starts_with("State Working through what waits. Backlog "),
        "{processing}"
    );
    assert!(
        processing.ends_with(
            "Waited longest What arrived 1 Jan 2030, 00:00 UTC. \
        Taken in the last minute 1 Event, 2 Logs and 0 Check-ins."
        ),
        "{processing}"
    );

    // Refusals are counted together, 10 seconds after the first.
    server.clock.advance(10 * SECOND);
    let refused = async {
        loop {
            let health = owner.open(&health.address).await;
            let refused = section(&health, "Refused in the last 24 hours");
            if refused != "Nothing was refused." {
                return refused;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    assert_eq!(
        soon(refused).await,
        "Checkout : 1 Event over the Rate limit"
    );

    server.clock.advance(50 * SECOND);
    let health = owner.open(&health.address).await;
    let processing = section(&health, "Processing");
    assert!(processing.starts_with(
        "State Stuck since 1 Jan 2030, 00:00 UTC: storing fails because of the disk, and is tried again every 10 \
        seconds."
    ), "{processing}");
    assert!(
        processing.ends_with("Taken in the last minute 0 Events, 0 Logs and 0 Check-ins."),
        "{processing}"
    );
    health.shows("<b>Needs attention.</b> Processing is stuck.</p>");
    let dashboard = owner.open("/").await;
    dashboard.shows("<b>Self-health needs attention.</b> Processing is stuck.");
    assert_eq!(dashboard.link("Open Self-health").unwrap(), health.address);

    // An Admin is no Operator.
    let members = admin.open("/members").await;
    assert_eq!(members.link("Self-health"), None);
    assert_eq!(admin.open(&health.address).await.status, 403);
    assert!(!admin.open("/").await.html.contains("Self-health"));
}

/// Makes every Event fail whose Issue would be called `title`, as if Warder had a bug.
fn refuse(server: &TestServer, title: &str) {
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let sql = format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = '{title}'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END"
    );
    main.execute_batch(&sql).unwrap();
}

#[tokio::test]
async fn an_operator_sees_what_was_set_aside_and_a_damaged_backlog() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut owner, "Checkout").await);
    let health = open_self_health(&mut owner).await;
    assert_eq!(section(&health, "Set aside"), "Nothing is set aside.");
    refuse(&server, "Bad");
    sdk.capture(&event_id(1), &json!({ "message": "Bad" }))
        .await;
    for _ in 0..2 {
        soon(server.clock.next_deadline()).await;
        server.clock.advance(SECOND);
    }
    let health = until_it_says(&mut owner, "Set aside", "1 envelope").await;
    let set_aside = section(&health, "Set aside");
    assert!(set_aside.starts_with("1 envelope, "), "{set_aside}");
    assert!(set_aside.contains(
        " in all. The newest Project Set aside Why the last try failed Checkout 1 Jan 2030, 00:00 UTC "
    ), "{set_aside}");
    assert!(set_aside.ends_with("refused by the test"), "{set_aside}");
    let dashboard = owner.open("/").await;
    dashboard.shows("Self-health needs attention.</b> Data was set aside. <a");

    // A page of the Backlog is damaged while Warder does not run.
    let stopped = server.stop().await;
    let path = stopped.data_dir().join("backlog.sqlite3");
    let mut file = std::fs::read(&path).unwrap();
    file[4096..8192].fill(0xff);
    std::fs::write(&path, file).unwrap();
    let server = stopped.start().await;
    let mut owner = owner.on(&server);
    let health = open_self_health(&mut owner).await;
    let set_aside = section(&health, "Set aside");
    assert!(set_aside.starts_with(
        "The Backlog was found damaged, and what could still be read was kept. The damaged file is \
        backlog.damaged in the data directory"
    ), "{set_aside}");
    let dashboard = owner.open("/").await;
    dashboard.shows("Self-health needs attention.</b> ");
    dashboard.shows(" The Backlog was damaged. <a");

    // Once the Operator deletes it, that is over.
    std::fs::remove_file(server.data_dir().join("backlog.damaged")).unwrap();
    let health = open_self_health(&mut owner).await;
    assert!(!section(&health, "Set aside").contains("damaged"));
}

#[tokio::test]
async fn an_operator_sees_that_all_notifications_are_muted_and_how_much_memory_warder_takes() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let health = open_self_health(&mut owner).await;
    assert_eq!(
        section(&health, "Notifications"),
        "Nothing holds them back."
    );
    let memory = section(&health, "Memory");
    if cfg!(target_os = "linux") {
        // The tests' own process, which runs many servers at once.
        let (size, unit) = memory.split_once(' ').unwrap();
        assert!(size.parse::<f64>().unwrap() > 0.0, "{memory}");
        assert!(["KB.", "MB.", "GB."].contains(&unit), "{memory}");
    } else {
        assert_eq!(
            memory,
            "This system does not say. On Linux, this page shows it."
        );
    }

    let settings = owner.open("/organisation/settings").await;
    owner.submit(&settings, "Mute all Notifications", &[]).await;
    let health = open_self_health(&mut owner).await;
    assert_eq!(
        section(&health, "Notifications"),
        "All Notifications are muted since 1 Jan 2030, 00:00 UTC. Nothing leaves this server."
    );
    health.shows("<b>Needs attention.</b> All Notifications are muted.</p>");
    let dashboard = owner.open("/").await;
    dashboard.shows("Self-health needs attention.</b> All Notifications are muted. <a");
}
