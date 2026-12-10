//! TLS that Warder serves by itself, with a certificate that it gets and renews.
//!
//! Those that need a certificate get it from an authority in Docker, so they run only when asked:
//! `cargo test --locked certificates:: -- --ignored`.

use std::{
    net::{SocketAddr, TcpListener},
    path::Path,
    time::Duration,
};

use jiff::Timestamp;
use reqwest::{Method, redirect};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use warder::Tls;

use crate::support::{
    authority::{Authority, BASE_URL, Shown},
    browser::Browser,
    get,
    people::set_up_in,
    process::WarderProcess,
    sdk::{Sdk, create_project, dsn, event_id, open_until_it_shows},
    server::TestServer,
    soon,
};

/// With a certificate authority that cannot be reached.
fn without_authority() -> Tls {
    let trusted = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    Tls {
        redirect_from: "127.0.0.1:0".parse().unwrap(),
        // Nothing listens there.
        directory: "https://127.0.0.1:1/directory".parse().unwrap(),
        trusted: Some(trusted.cert.pem()),
    }
}

#[tokio::test]
async fn plain_requests_are_sent_to_the_same_address_at_https() {
    let base_url = "https://warder.example.com/tools";
    let server = TestServer::start_with_tls(base_url, without_authority()).await;
    let plain = format!("http://{}", server.plain_address());
    for address in [
        "/",
        "/tools/projects/3?page=2",
        "/up",
        "//elsewhere.example.com/",
        "/.well-known/acme-challenge/unknown",
    ] {
        let answer = get(format!("{plain}{address}")).await;
        assert_eq!(answer.status(), 308);
        let expected = format!("https://warder.example.com{address}");
        assert_eq!(answer.headers()["location"], *expected);
    }

    // Whatever it is, and whatever host it names.
    let client = reqwest::Client::builder().redirect(redirect::Policy::none());
    let request = client
        .build()
        .unwrap()
        .request(Method::POST, format!("{plain}/tools/api/1/envelope/"))
        .header("host", "elsewhere.example.com")
        .body("{}");
    let answer = request.send().await.unwrap();
    assert_eq!(answer.status(), 308);
    let expected = "https://warder.example.com/tools/api/1/envelope/";
    assert_eq!(answer.headers()["location"], expected);

    let mut stream = TcpStream::connect(server.plain_address()).await.unwrap();
    let about_the_server = b"OPTIONS * HTTP/1.1\r\nhost: a\r\nconnection: close\r\n\r\n";
    stream.write_all(about_the_server).await.unwrap();
    let mut answer = String::new();
    soon(stream.read_to_string(&mut answer)).await.unwrap();
    let expected = "location: https://warder.example.com/\r\n";
    assert!(answer.contains(expected), "{answer}");
}

#[tokio::test]
async fn while_there_is_no_certificate_it_is_asked_for_with_growing_pauses() {
    let server = TestServer::start_with_tls(BASE_URL, without_authority()).await;
    for minutes in [1, 3, 9, 27, 60, 60] {
        let pause = Duration::from_secs(minutes * 60);
        let next = server.clock.now() + pause;
        // Until then, it waits for nothing else.
        sleeps_until(&server, next).await;
        server.clock.advance(pause);
    }
}

#[tokio::test]
async fn a_client_that_never_agrees_on_the_encryption_is_let_go() {
    let server = TestServer::start_with_tls(BASE_URL, without_authority()).await;
    let mut silent = TcpStream::connect(server.address()).await.unwrap();
    let give_up_at = server.clock.now() + Duration::from_secs(10);
    soon(async {
        while !server.clock.deadlines().contains(&give_up_at) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    server.clock.advance(Duration::from_secs(10));
    assert_eq!(soon(silent.read(&mut [0])).await.unwrap(), 0);
}

#[tokio::test]
async fn warder_stops_cleanly_while_it_has_no_certificate() {
    let data_dir = tempfile::tempdir().unwrap();
    let settings = [
        ("BASE_URL", BASE_URL),
        ("TLS_LISTEN_ADDR", "127.0.0.1:0"),
        ("REDIRECT_LISTEN_ADDR", "127.0.0.1:0"),
        ("ACME_DIRECTORY", "https://127.0.0.1:1/directory"),
    ];
    let warder = WarderProcess::start_with(data_dir.path(), &settings);
    let answer = get(format!("http://{}/up", warder.plain_address())).await;
    assert_eq!(
        answer.headers()["location"],
        "https://warder.example.com/up"
    );
    let exited = warder.stop();
    assert!(exited.status.success(), "{}", exited.status);
    assert_eq!(exited.logged("stopped"), 1);
}

#[tokio::test]
async fn what_keeps_warder_from_serving_tls_stops_the_start_and_says_what_to_do() {
    let data_dir = tempfile::tempdir().unwrap();
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().unwrap().to_string();
    let free = "127.0.0.1:0";
    for (base_url, tls, redirect) in [
        ("https://127.0.0.1", free, free),
        ("https://localhost", free, free),
        (BASE_URL, &taken, free),
        (BASE_URL, free, &taken),
    ] {
        let settings = [
            ("BASE_URL", base_url),
            ("TLS_LISTEN_ADDR", tls),
            ("REDIRECT_LISTEN_ADDR", redirect),
            ("ACME_DIRECTORY", "https://127.0.0.1:1/directory"),
        ];
        let refused = WarderProcess::start_refused(data_dir.path(), &settings);
        assert_eq!(refused.status.code(), Some(1), "{settings:?}");
        let error = refused.log.last().unwrap()["fields"]["error"].to_string();
        assert!(error.contains("LISTEN_ADDR"), "{error}");
    }
}

/// Starts the binary with `authority`, and leads port 80 of the host to it.
fn start(data_dir: &Path, authority: &Authority) -> WarderProcess {
    let trusted = data_dir.join("trusted-by-the-test");
    std::fs::write(&trusted, authority.certificate()).unwrap();
    let settings = [
        ("BASE_URL", BASE_URL),
        ("TLS_LISTEN_ADDR", "127.0.0.1:0"),
        ("REDIRECT_LISTEN_ADDR", "127.0.0.1:0"),
        ("ACME_DIRECTORY", &authority.directory()),
        ("SSL_CERT_FILE", trusted.to_str().unwrap()),
    ];
    let warder = WarderProcess::start_with(data_dir, &settings);
    authority.lead_to(warder.plain_address().parse().unwrap());
    warder
}

/// Waits until the binary shows a certificate other than `before`.
async fn next_certificate(
    authority: &Authority,
    warder: &WarderProcess,
    before: Option<&Shown>,
) -> Shown {
    let address = warder.address().parse().unwrap();
    soon(async {
        loop {
            let shown = authority.shown_at(address).await;
            if let Some(shown) = shown.filter(|it| Some(it) != before) {
                return shown;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn on_its_first_start_warder_gets_a_certificate_and_serves_pages_and_ingest_with_it() {
    let mut authority = Authority::start().await;
    let data_dir = tempfile::tempdir().unwrap();
    let warder = start(data_dir.path(), &authority);
    let address: SocketAddr = warder.address().parse().unwrap();
    next_certificate(&authority, &warder, None).await;

    // A client that says nothing holds up nobody.
    let _silent = TcpStream::connect(address).await.unwrap();
    let tunnel = authority.tunnel_to(address).await;
    let browser = Browser::at(tunnel.clone(), BASE_URL.to_owned());
    let (mut browser, _) = set_up_in(browser, "").await;
    let settings = create_project(&mut browser, "Checkout").await;
    let dsn = dsn(&settings).unwrap();
    let (key, rest) = dsn
        .strip_prefix("https://")
        .and_then(|it| it.split_once('@'))
        .unwrap();
    assert_eq!(rest, "warder.example.com/1");
    let near = tunnel.strip_prefix("http://").unwrap();
    let sdk = Sdk::with_dsn(&format!("http://{key}@{near}/1"));
    let event = serde_json::json!({ "message": "It broke" });
    sdk.capture(&event_id(1), &event).await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;

    // Plain HTTP is for the authority only.
    let plain = format!("http://{}/projects", warder.plain_address());
    let location = get(plain).await.headers()["location"].clone();
    assert_eq!(location, "https://warder.example.com/projects");

    assert!(warder.stop().status.success());
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_certificate_and_the_account_are_still_there_after_a_restart() {
    let authority = Authority::start().await;
    let data_dir = tempfile::tempdir().unwrap();
    let warder = start(data_dir.path(), &authority);
    let first = next_certificate(&authority, &warder, None).await;
    warder.kill();

    // The authority is not needed for what is there already.
    authority.pause();
    let warder = start(data_dir.path(), &authority);
    let address = warder.address().parse().unwrap();
    assert_eq!(authority.shown_at(address).await.as_ref(), Some(&first));
    warder.stop();
    authority.go_on();

    // It is asked when to renew after each start, and the answer is: now.
    let hour = Duration::from_secs(60 * 60);
    let now = Timestamp::now();
    authority.advise(&first, now - 2 * hour, now - hour).await;
    let warder = start(data_dir.path(), &authority);
    next_certificate(&authority, &warder, Some(&first)).await;
    warder.stop();
    let log = authority.log();
    assert!(log.contains("There are now 1 accounts in memory"), "{log}");
    assert!(!log.contains("There are now 2 accounts"), "{log}");
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn warder_does_not_wake_between_renewals() {
    let authority = Authority::start().await;
    let data_dir = tempfile::tempdir().unwrap();
    let warder = start(data_dir.path(), &authority);
    next_certificate(&authority, &warder, None).await;
    // As in `process::an_idle_server_with_cron_monitors_and_channels_does_not_wake_and_writes_nothing`.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let activity = warder.activity();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(warder.activity(), activity);
}

const HOUR: Duration = Duration::from_secs(60 * 60);

/// Moves the clock by the few seconds that Warder waits for the authority, until it shows a certificate
/// other than `before` and sleeps until one time, at least an hour later. Returns both.
async fn settle(
    authority: &Authority,
    server: &TestServer,
    before: Option<&Shown>,
) -> (Shown, Timestamp) {
    soon(async {
        loop {
            let (now, deadlines) = (server.clock.now(), server.clock.deadlines());
            if let [only] = deadlines[..]
                && only >= now + HOUR
                && let Some(shown) = authority.shown_at(server.address()).await
                && Some(&shown) != before
            {
                return (shown, only);
            }
            let_it_ask(server).await;
        }
    })
    .await
}

/// Moves the clock on if Warder waits before it asks the authority whether it is done. It gives up after two
/// minutes of its clock, so the authority gets some real time for each step.
async fn let_it_ask(server: &TestServer) {
    let asks_before = server.clock.now() + Duration::from_secs(8);
    let deadlines = server.clock.deadlines();
    if let Some(next) = deadlines.first().filter(|it| **it <= asks_before) {
        advance_to(server, *next);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
}

/// Moves the clock to `time`.
fn advance_to(server: &TestServer, time: Timestamp) {
    let left = time.duration_since(server.clock.now());
    server.clock.advance(left.try_into().unwrap());
}

/// Waits until the server sleeps until `time` and nothing else.
async fn sleeps_until(server: &TestServer, time: Timestamp) {
    soon(async {
        while server.clock.deadlines() != [time] {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_certificate_is_renewed_when_the_authority_says() {
    let authority = Authority::start().await;
    let server = TestServer::start_with_tls(BASE_URL, authority.tls()).await;
    authority.lead_to(server.plain_address());
    let (first, mut next) = settle(&authority, &server, None).await;

    // Long before two thirds of the 90 days. This authority wants to be asked every 6 hours, and this is
    // between two of those times, as `settle` needs an hour without anything due.
    assert_eq!(next.duration_since(server.clock.now()).as_hours(), 6);
    let start = next + 37 * HOUR;
    let end = start + 4 * HOUR;
    authority.advise(&first, start, end).await;
    loop {
        // There is never more than one thing to wait for.
        sleeps_until(&server, next).await;
        assert!(next < end, "{next} is after {end}");
        advance_to(&server, next);
        let (shown, later) = settle(&authority, &server, None).await;
        if shown != first {
            break;
        }
        assert!(later > next);
        next = later;
    }
    assert!(server.clock.now() >= start, "{}", server.clock.now());
    let log = authority.log();
    assert!(log.contains("There are now 1 accounts in memory"), "{log}");
    assert!(!log.contains("There are now 2 accounts"), "{log}");
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn without_advice_a_certificate_is_renewed_after_two_thirds_of_its_lifetime() {
    let mut authority = Authority::start().await;
    let tls = authority.tls_without_advice().await;
    let server = TestServer::start_with_tls(BASE_URL, tls).await;
    authority.lead_to(server.plain_address());
    let (first, next) = settle(&authority, &server, None).await;
    let lifetime = first.not_after.duration_since(first.not_before);
    assert_eq!(lifetime.as_hours(), 90 * 24 - 1, "less a second");
    // 60 of the 90 days, less two thirds of that second.
    let expected = first.not_before + 60 * 24 * HOUR;
    assert_eq!(next.duration_since(expected).as_secs(), 0, "{next}");

    advance_to(&server, next);
    settle(&authority, &server, Some(&first)).await;
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_failed_renewal_keeps_the_certificate_and_is_tried_again_with_growing_pauses() {
    let mut authority = Authority::start().await;
    let tls = authority.tls_without_advice().await;
    let server = TestServer::start_with_tls(BASE_URL, tls).await;
    authority.lead_to(server.plain_address());
    let (first, next) = settle(&authority, &server, None).await;

    authority.set_down(true);
    advance_to(&server, next);
    for minutes in [1, 3, 9, 27] {
        let next = server.clock.now() + Duration::from_secs(minutes * 60);
        sleeps_until(&server, next).await;
        let shown = authority.shown_at(server.address()).await;
        assert_eq!(shown.as_ref(), Some(&first));
        authority.set_down(minutes < 27);
        advance_to(&server, next);
    }
    settle(&authority, &server, Some(&first)).await;
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_host_that_does_not_lead_to_warder_gets_its_certificate_once_it_does() {
    let authority = Authority::start().await;
    authority.lead_nowhere();
    let server = TestServer::start_with_tls(BASE_URL, authority.tls()).await;
    let pause = Duration::from_secs(60);
    let failed_at = fail_once(&server, pause).await;
    assert_eq!(authority.shown_at(server.address()).await, None);
    authority.lead_to(server.plain_address());
    advance_to(&server, failed_at + pause);
    settle(&authority, &server, None).await;
}

/// Moves the clock through one try that fails, until the server sleeps for `pause`. Returns when it failed.
async fn fail_once(server: &TestServer, pause: Duration) -> Timestamp {
    soon(async {
        loop {
            let now = server.clock.now();
            let deadlines = server.clock.deadlines();
            if deadlines == [now + pause] {
                return now;
            }
            let_it_ask(server).await;
        }
    })
    .await
}
