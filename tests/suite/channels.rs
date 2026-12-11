//! Channels, and where they may lead.

use std::{fs, time::Duration};

use standardwebhooks::Webhook;

use crate::support::{
    browser::{Browser, Page},
    get,
    internet::{Internet, Received, Step, in_url},
    people::{AMIRA, set_up},
    process::WarderProcess,
    sdk::{create_project, open_until_it_shows},
    server::TestServer,
    soon,
};

const PAGE: &str = "/projects/1/notifications";
const HOOK: &str = "https://hooks.example.com/in/4f9a?token=s3cr3t-token";
/// A public address. Nobody is asked there: the test's own network has someone else at it.
const PUBLIC: &str = "93.184.215.14";

/// A server whose Channels are in `internet`, with the Project "Shop" and its Owner.
async fn shop(internet: &Internet) -> (TestServer, Browser) {
    shop_with(internet, "", false).await
}

/// The same, with the hosts that the Operator lists.
async fn shop_with(internet: &Internet, hosts: &str, only: bool) -> (TestServer, Browser) {
    let server = TestServer::start_with_outbound(internet.outbound(hosts, only)).await;
    let (mut amira, _) = set_up(&server).await;
    create_project(&mut amira, "Shop").await;
    (server, amira)
}

/// Adds a webhook Channel, and returns the page that shows its signing secret.
async fn add(browser: &mut Browser, name: &str, address: &str) -> Page {
    let page = browser.open(PAGE).await;
    let fields = [("name", name), ("address", address)];
    browser.submit(&page, "Add webhook Channel", &fields).await
}

/// The signing secret that `page` shows.
#[track_caller]
fn secret(page: &Page) -> String {
    let mut code = page.code().into_iter();
    let secret = code.find(|code| code.starts_with("whsec_"));
    secret.unwrap_or_else(|| panic!("no secret in {}", page.html))
}

/// Whether `received` is signed with `secret`, as a library says that knows nothing of Warder.
fn verify(server: &TestServer, secret: &str, received: &Received) -> bool {
    let now = server.clock.now().as_second();
    let webhook = Webhook::new(secret).unwrap();
    let verified = webhook.verify_with_timestamp(&received.body, &received.headers, now);
    verified.is_ok()
}

#[tokio::test]
async fn a_test_reaches_a_public_address_signed_and_the_row_says_so() {
    let internet = Internet::new();
    let mut receiver = internet.receiver("hooks.example.com", PUBLIC).await;
    let (server, mut amira) = shop(&internet).await;

    let added = add(&mut amira, "On call", HOOK).await;
    added.shows("<b>On call</b>");
    let secret = secret(&added);
    let tested = amira.submit(&added, "Send test", &[]).await;
    tested.shows("The test was delivered");

    let mut received = receiver.next().await;
    assert_eq!(received.line, "POST /in/4f9a?token=s3cr3t-token HTTP/1.1");
    assert_eq!(received.header("host"), "hooks.example.com");
    assert_eq!(received.header("content-type"), "application/json");
    let link = format!("{}/projects/1/issues", server.origin());
    assert_eq!(
        received.json(),
        serde_json::json!({
            "version": 1,
            "kind": "test",
            "project": { "id": 1, "name": "Shop", "url": link },
        })
    );
    assert!(verify(&server, &secret, &received));
    received.body[0] ^= 1;
    assert!(!verify(&server, &secret, &received));
    received.body[0] ^= 1;
    received
        .headers
        .insert("webhook-id", "other".parse().unwrap());
    assert!(!verify(&server, &secret, &received));
    assert!(receiver.is_empty());
}

/// Gives the only Channel another address, and returns what its row says about a test.
async fn test_at(browser: &mut Browser, address: &str) -> String {
    let page = browser.open(PAGE).await;
    let fields = [("address", address)];
    let saved = browser.submit(&page, "Save Channel", &fields).await;
    saved.shows("The Channel was saved.");
    saved.shows("Not tested yet.");
    let tested = browser.submit(&saved, "Send test", &[]).await;
    assert_eq!(tested.status, 200);
    tested.section("Channels").unwrap()
}

const BLOCKED: &str = "The address is blocked, because it is not a public one. The Operator of this server can \
    allow it with the setting CHANNEL_HOSTS.";
const DELIVERED: &str = "The test was delivered 1 Jan 2030, 00:00 UTC.";
const UNREACHED: &str = "The receiver could not be reached.";

#[track_caller]
fn says(row: &str, text: &str) {
    assert!(row.contains(text), "no {text:?} in {row}");
}

#[tokio::test]
async fn a_channel_is_changed_turned_off_and_deleted() {
    let internet = Internet::new();
    let mut old = internet.receiver("hooks.example.com", PUBLIC).await;
    let mut new = internet.receiver("new.example.com", "93.184.215.15").await;
    let (server, mut amira) = shop(&internet).await;
    let settings = amira.open("/projects/1/settings").await;
    let page = amira.open(&settings.link("Notifications").unwrap()).await;
    assert_eq!(page.address, PAGE);
    page.shows("No Channels yet.");
    let first = secret(&add(&mut amira, "On call", HOOK).await);

    // Without an address, it keeps the one it has.
    let page = amira.open(PAGE).await;
    let typed = [("name", " Ops <1> ")];
    let renamed = amira.submit(&page, "Save Channel", &typed).await;
    renamed.shows("<b>Ops &#60;1&#62;</b>");
    let tested = amira.submit(&renamed, "Send test", &[]).await;
    tested.shows(DELIVERED);
    let received = old.next().await;
    assert!(verify(&server, &first, &received));
    let id = received.header("webhook-id").to_owned();

    // The secret stays when the address changes, and what was tested does not count for the new one.
    says(
        &test_at(&mut amira, "https://new.example.com").await,
        DELIVERED,
    );
    let received = new.next().await;
    assert_eq!(received.line, "POST / HTTP/1.1");
    assert!(verify(&server, &first, &received));
    assert_ne!(received.header("webhook-id"), id);

    let page = amira.open(PAGE).await;
    let renewed = amira.submit(&page, "Make new secret", &[]).await;
    renewed.shows("Not tested yet.");
    let second = secret(&renewed);
    amira.submit(&renewed, "Send test", &[]).await;
    let received = new.next().await;
    assert!(verify(&server, &second, &received));
    assert!(!verify(&server, &first, &received));

    // While it is off, also a form that was open sends nothing.
    let off = amira.submit(&renewed, "Turn off", &[]).await;
    off.shows(">Off</span>");
    assert!(!off.offers("Send test"));
    let sent = amira.submit(&renewed, "Send test", &[]).await;
    assert_eq!(sent.status, 404);
    let on = amira.submit(&off, "Turn on", &[]).await;
    on.shows(">On</span>");
    amira.submit(&on, "Send test", &[]).await.shows(DELIVERED);
    new.next().await;

    let deleted = amira.submit(&on, "Delete Channel", &[]).await;
    deleted.shows("The Channel was deleted.");
    deleted.shows("No Channels yet.");
    for button in [
        "Send test",
        "Turn off",
        "Save Channel",
        "Make new secret",
        "Delete Channel",
    ] {
        assert_eq!(amira.submit(&on, button, &[]).await.status, 404, "{button}");
    }
    assert!(old.is_empty() && new.is_empty());
}

#[tokio::test]
async fn a_channel_belongs_to_its_project() {
    let internet = Internet::new();
    let (_server, mut amira) = shop(&internet).await;
    create_project(&mut amira, "Till").await;
    let added = add(&mut amira, "On call", HOOK).await;
    for button in [
        "Send test",
        "Turn off",
        "Save Channel",
        "Make new secret",
        "Delete Channel",
    ] {
        let (action, fields) = added.form(button);
        let action = action.replace("/projects/1/", "/projects/2/");
        assert_eq!(amira.post(&action, &fields).await.status, 404, "{button}");
    }
    let of_other = amira.open("/projects/2/notifications").await;
    of_other.shows("No Channels yet.");
    let page = amira.open(PAGE).await;
    page.shows("<b>On call</b>");
    page.shows("Not tested yet.");
    assert!(internet.looked_up().is_empty());
}

#[tokio::test]
async fn an_address_that_cannot_be_sent_to_is_refused() {
    let internet = Internet::new();
    let (_server, mut amira) = shop(&internet).await;
    let long = format!("https://example.com/{}", "a".repeat(2048));
    let such_as = "Enter an address such as https://example.com/hooks/1.";
    let leave_out = "Leave out the user name, the password and whatever follows a #.";
    let wrong = [
        ("", "Enter the address of the receiver."),
        ("example.com/hooks", such_as),
        ("ftp://example.com/", such_as),
        ("file:///etc/passwd", such_as),
        ("gopher://127.0.0.1:6379/_", such_as),
        ("https://", such_as),
        ("https://example.com:99999/", such_as),
        ("https://1.2.3.4.5/", such_as),
        ("https://me:pass@example.com/", leave_out),
        ("https://example.com@127.0.0.1/", leave_out),
        ("https://example.com/#top", leave_out),
        (&long, "Use at most 2,048 characters."),
    ];
    for (address, problem) in wrong {
        let refused = add(&mut amira, "On call", address).await;
        assert_eq!(refused.status, 422, "{address}");
        assert!(
            refused.html.contains(problem),
            "{address}: {}",
            refused.html
        );
        assert_eq!(refused.form("Add webhook Channel").1["name"], "On call");
    }
    let refused = add(&mut amira, " ", HOOK).await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Enter a name."));
    amira.open(PAGE).await.shows("No Channels yet.");

    add(&mut amira, "On call", HOOK).await;
    let page = amira.open(PAGE).await;
    for (address, problem) in &wrong[1..] {
        let typed = [("name", "Other"), ("address", address)];
        let refused = amira.submit(&page, "Save Channel", &typed).await;
        assert_eq!(refused.status, 422, "{address}");
        assert!(
            refused.html.contains(problem),
            "{address}: {}",
            refused.html
        );
    }
    amira.open(PAGE).await.shows("<b>On call</b>");
}

/// Each with what it is. The first and the last of a range stand for it.
const NOT_PUBLIC: &[&str] = &[
    // This host, also as "any address".
    "0.0.0.0",
    "0.255.255.255",
    "127.0.0.1",
    "127.255.255.254",
    "::",
    "::1",
    // Private.
    "10.0.0.0",
    "10.255.255.255",
    "172.16.0.0",
    "172.31.255.255",
    "192.168.0.0",
    "192.168.255.255",
    "fc00::1",
    "fdff:ffff::1",
    "fec0::1",
    // Carrier-grade NAT.
    "100.64.0.0",
    "100.127.255.255",
    // Link-local.
    "169.254.0.1",
    "169.254.255.255",
    "fe80::1",
    "febf:ffff::1",
    // Where clouds answer about a server.
    "169.254.169.254",
    "169.254.170.2",
    "100.100.100.200",
    "192.0.0.192",
    "168.63.129.16",
    "fd00:ec2::254",
    "fd20:ce::254",
    // Multicast, reserved and broadcast.
    "224.0.0.1",
    "239.255.255.255",
    "240.0.0.1",
    "255.255.255.255",
    "ff02::1",
    "ff0e::1",
    // For protocols, tests and examples.
    "192.0.0.1",
    "192.0.2.1",
    "192.88.99.1",
    "198.18.0.1",
    "198.19.255.255",
    "198.51.100.1",
    "203.0.113.1",
    "100::1",
    "2001:2::1",
    "2001:10::1",
    "2001:20::1",
    "2001:db8::1",
    "3fff::1",
    "3fff:fff::1",
    "5f00::1",
    // Never given to anyone.
    "4000::1",
    "1fff::1",
    // IPv4 inside IPv6: mapped, translated, compatible, NAT64 in both forms, 6to4 and Teredo.
    "::ffff:127.0.0.1",
    "::ffff:10.0.0.1",
    "::ffff:169.254.169.254",
    "::ffff:0:127.0.0.1",
    "::127.0.0.1",
    "64:ff9b::127.0.0.1",
    "64:ff9b::10.0.0.1",
    "64:ff9b::169.254.169.254",
    "64:ff9b::168.63.129.16",
    "64:ff9b:1::8.8.8.8",
    "2002:7f00:1::1",
    "2002:a00:1::1",
    "2001:0:4136:e378:8000:63bf:3fff:fdd2",
];

#[tokio::test]
async fn an_address_that_is_not_public_is_blocked_however_a_channel_leads_there() {
    let internet = Internet::new();
    let (_server, mut amira) = shop(&internet).await;
    add(&mut amira, "On call", HOOK).await;
    for address in NOT_PUBLIC {
        let url = format!("https://{}/", in_url(address));
        let row = test_at(&mut amira, &url).await;
        assert!(row.contains(BLOCKED), "{url}: {row}");

        internet.name("hooks.example.com", &[&[address]]);
        let row = test_at(&mut amira, HOOK).await;
        assert!(row.contains(BLOCKED), "a name for {address}: {row}");
        // Where it leads is not said.
        assert!(!row.contains(address), "{row}");
    }
    // One among others is enough, wherever it stands.
    for answer in [
        ["10.0.0.5", PUBLIC, "93.184.215.15"],
        [PUBLIC, "10.0.0.5", "93.184.215.15"],
        [PUBLIC, "93.184.215.15", "::1"],
    ] {
        internet.name("hooks.example.com", &[&answer]);
        says(&test_at(&mut amira, HOOK).await, BLOCKED);
    }
    assert!(internet.connected_to().is_empty());
}

#[tokio::test]
async fn odd_ways_to_write_an_address_are_read_before_it_is_checked() {
    let internet = Internet::new();
    let (_server, mut amira) = shop(&internet).await;
    add(&mut amira, "On call", HOOK).await;
    for host in [
        "127.1",
        "127.0.1",
        "2130706433",
        "0x7f000001",
        "0x7f.1",
        "0177.0.0.1",
        "017700000001",
        "127.0.0.1.",
        "%31%32%37.0.0.1",
        "１２７.0.0.1",
        "127。0。0。1",
        "①②⑦.0.0.1",
        "0xa9fea9fe",
        "0",
        "[::ffff:7f00:1]",
        "[0:0:0:0:0:ffff:127.0.0.1]",
        "[0000::0001]",
    ] {
        let row = test_at(&mut amira, &format!("https://{host}/")).await;
        assert!(row.contains(BLOCKED), "{host}: {row}");
    }
    // None of them was taken for a name, which a system could read in yet another way.
    assert!(internet.looked_up().is_empty());
    assert!(internet.connected_to().is_empty());
}

#[tokio::test]
async fn addresses_beside_those_that_are_set_apart_are_public() {
    let internet = Internet::new();
    let (_server, mut amira) = shop(&internet).await;
    add(&mut amira, "On call", HOOK).await;
    let mut expected = Vec::new();
    for address in [
        "1.1.1.1",
        "9.255.255.255",
        "11.0.0.0",
        "100.63.255.255",
        "100.128.0.0",
        "126.255.255.255",
        "128.0.0.0",
        "168.63.129.15",
        "169.253.255.255",
        "169.255.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "192.0.1.0",
        "192.0.78.9",
        "192.167.255.255",
        "192.169.0.0",
        "198.17.255.255",
        "198.20.0.0",
        "223.255.255.255",
        "2001:200::1",
        "2001:4860:4860::8888",
        "2606:4700:4700::1111",
        "2a00:1450:4009:80b::200e",
        "3ffe::1",
        // A server without IPv4 reaches 8.8.8.8 like this.
        "64:ff9b::808:808",
    ] {
        internet.name("hooks.example.com", &[&[address]]);
        // Nobody is there.
        says(&test_at(&mut amira, HOOK).await, UNREACHED);
        expected.push(format!("{}:443", in_url(address)));
    }
    assert_eq!(internet.connected_to(), expected);
}

#[tokio::test]
async fn a_name_is_looked_up_once_for_each_attempt_and_the_checked_address_is_used() {
    let internet = Internet::new();
    let mut receiver = internet.receiver("hooks.example.com", PUBLIC).await;
    let inside = internet
        .receiver_at("10.0.0.5:443", Some("hooks.example.com"))
        .await;
    internet.name("hooks.example.com", &[&[PUBLIC], &["10.0.0.5"], &[PUBLIC]]);
    let (_server, mut amira) = shop(&internet).await;
    let mut page = add(&mut amira, "On call", HOOK).await;
    for expected in [DELIVERED, BLOCKED, DELIVERED] {
        page = amira.submit(&page, "Send test", &[]).await;
        says(&page.section("Channels").unwrap(), expected);
    }
    assert_eq!(internet.looked_up(), ["hooks.example.com"; 3]);
    let there = format!("{PUBLIC}:443");
    assert_eq!(internet.connected_to(), [there.as_str(); 2]);
    receiver.next().await;
    receiver.next().await;
    assert!(receiver.is_empty() && inside.is_empty());

    // If nobody is at the first address, the next one is tried, but not all that a name can have.
    let many = [
        "2606:4700::1",
        "93.184.215.1",
        PUBLIC,
        "93.184.215.2",
        "93.184.215.3",
    ];
    internet.name("hooks.example.com", &[&many]);
    let page = amira.submit(&page, "Send test", &[]).await;
    page.shows(DELIVERED);
    receiver.next().await;
    let expected = ["[2606:4700::1]:443", "93.184.215.1:443", &there];
    assert_eq!(internet.connected_to()[2..], expected);
    internet.name("hooks.example.com", &[&["93.184.215.1"; 100]]);
    let page = amira.submit(&page, "Send test", &[]).await;
    page.shows(UNREACHED);
    assert_eq!(internet.connected_to().len(), 5 + 4);
    assert_eq!(internet.looked_up().len(), 5);

    internet.name("hooks.example.com", &[&[]]);
    let page = amira.submit(&page, "Send test", &[]).await;
    page.shows("The host in the address was not found.");
    let row = test_at(&mut amira, "https://unknown.example.com/").await;
    says(&row, "The host in the address was not found.");
}

#[tokio::test]
async fn the_operator_lists_the_private_addresses_that_a_channel_may_reach() {
    let internet = Internet::new();
    let name = Some("chat.internal");
    let mut inside = internet.receiver_at("10.0.0.5:8443", name).await;
    let mut other_port = internet.receiver_at("10.0.0.5:443", name).await;
    let mut other = internet.receiver_at("10.0.0.6:8443", name).await;
    let mut by_ip = internet.receiver_at("[fd00::7]:443", Some("fd00::7")).await;
    internet.name("chat.internal", &[&["10.0.0.5"]]);
    internet.name("evil.example.com", &[&["10.0.0.5"]]);
    let hosts = "Chat.Internal:8443=10.0.0.5  [fd00::7]:443";
    let (_server, mut amira) = shop_with(&internet, hosts, false).await;
    add(&mut amira, "On call", HOOK).await;

    let listed = "https://chat.internal:8443/hook";
    says(&test_at(&mut amira, listed).await, DELIVERED);
    assert_eq!(inside.next().await.header("host"), "chat.internal:8443");
    // The same host, written in other ways.
    says(
        &test_at(&mut amira, "https://CHAT.internal:8443/").await,
        DELIVERED,
    );
    inside.next().await;
    internet.name("chat.internal", &[&["::ffff:10.0.0.5"]]);
    says(&test_at(&mut amira, listed).await, DELIVERED);
    inside.next().await;
    says(&test_at(&mut amira, "https://[fd00::7]/").await, DELIVERED);
    assert_eq!(by_ip.next().await.header("host"), "[fd00::7]");

    // Only all of it together: the host, the port and the address.
    let before = internet.connected_to().len();
    for address in [
        "https://chat.internal/",
        "https://evil.example.com:8443/",
        "https://10.0.0.5:8443/",
        "https://[fd00::7]:8443/",
        "https://[fd00::8]/",
    ] {
        let row = test_at(&mut amira, address).await;
        assert!(row.contains(BLOCKED), "{address}: {row}");
    }
    for answer in [&["10.0.0.6"][..], &["10.0.0.5", "10.0.0.6"]] {
        internet.name("chat.internal", &[answer]);
        says(&test_at(&mut amira, listed).await, BLOCKED);
    }
    // Encryption is still needed.
    internet.name("chat.internal", &[&["10.0.0.5"]]);
    let row = test_at(&mut amira, "http://chat.internal:8443/").await;
    says(&row, "Connections without encryption are blocked.");
    assert_eq!(internet.connected_to().len(), before);
    for receiver in [&mut inside, &mut other_port, &mut other, &mut by_ip] {
        assert!(receiver.is_empty());
    }
}

#[tokio::test]
async fn a_connection_without_encryption_needs_the_operator() {
    let internet = Internet::new();
    let public = format!("{PUBLIC}:80");
    let mut plain = internet.receiver_at(&public, None).await;
    let mut inside = internet.receiver_at("10.0.0.5:8080", None).await;
    internet.name("hooks.example.com", &[&[PUBLIC]]);
    internet.name("chat.internal", &[&["10.0.0.5"]]);
    let (server, mut amira) = shop(&internet).await;
    add(&mut amira, "On call", HOOK).await;
    for address in ["http://hooks.example.com/", "http://chat.internal:8080/"] {
        let row = test_at(&mut amira, address).await;
        says(
            &row,
            "Connections without encryption are blocked. Use an address that starts with https. The \
            Operator of this server can also allow it with the setting CHANNEL_HOSTS.",
        );
    }
    assert!(internet.connected_to().is_empty());

    // It is the server's setting, so it needs a restart, and no form changes it.
    let hosts = "hooks.example.com:80=unencrypted chat.internal:8080=unencrypted,10.0.0.5";
    let stopped = server.stop().await;
    let server = stopped.with_outbound(internet.outbound(hosts, false));
    let server = server.start().await;
    let mut amira = amira.on(&server);
    for (address, receiver) in [
        ("http://hooks.example.com/", &mut plain),
        ("http://chat.internal:8080/", &mut inside),
    ] {
        says(&test_at(&mut amira, address).await, DELIVERED);
        receiver.next().await;
    }
    // Being allowed without encryption does not make an address public.
    internet.name("hooks.example.com", &[&["10.0.0.5"]]);
    says(
        &test_at(&mut amira, "http://hooks.example.com/").await,
        BLOCKED,
    );
}

#[tokio::test]
async fn the_operator_can_allow_only_what_is_listed() {
    let internet = Internet::new();
    let mut listed = internet.receiver("hooks.example.com", PUBLIC).await;
    let other = internet
        .receiver("other.example.com", "93.184.215.15")
        .await;
    let (_server, mut amira) = shop_with(&internet, "hooks.example.com:443", true).await;
    add(&mut amira, "On call", "https://other.example.com/").await;
    for address in [
        "https://other.example.com/",
        "https://hooks.example.com:8443/",
        "https://a.hooks.example.com/",
        "https://93.184.215.14/",
        "https://10.0.0.5/",
    ] {
        let row = test_at(&mut amira, address).await;
        says(
            &row,
            "The address is blocked, because this server sends only to hosts that are listed. The \
            Operator of this server can allow it with the setting CHANNEL_HOSTS.",
        );
    }
    // Not even their names were looked up.
    assert!(internet.looked_up().is_empty());
    says(&test_at(&mut amira, HOOK).await, DELIVERED);
    listed.next().await;
    internet.name("hooks.example.com", &[&["10.0.0.5"]]);
    says(&test_at(&mut amira, HOOK).await, BLOCKED);
    assert!(listed.is_empty() && other.is_empty());
}

#[tokio::test]
async fn a_receiver_needs_a_certificate_for_the_host_in_the_address() {
    let internet = Internet::new();
    let there = format!("{PUBLIC}:443");
    internet.name("hooks.example.com", &[&[PUBLIC]]);
    let (_server, mut amira) = shop(&internet).await;
    add(&mut amira, "On call", HOOK).await;
    let untrusted = Internet::new();
    for (certificate_for, from) in [
        ("other.example.com", &internet),
        // For the address, but the host is a name.
        (PUBLIC, &internet),
        ("hooks.example.com", &untrusted),
    ] {
        let receiver = from.receiver_at(&there, Some(certificate_for)).await;
        internet.place(&there, &receiver);
        let row = test_at(&mut amira, HOOK).await;
        says(
            &row,
            "The receiver’s certificate is not valid for the host in the address, or this server does \
            not trust it.",
        );
        assert!(receiver.is_empty());
    }
    // One that does not encrypt gets nothing either.
    let plain = internet.receiver_at(&there, None).await;
    let row = test_at(&mut amira, HOOK).await;
    says(
        &row,
        "No encrypted connection to the receiver could be made.",
    );
    assert!(plain.is_empty());
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let internet = Internet::new();
    let mut receiver = internet.receiver("hooks.example.com", PUBLIC).await;
    let other = internet
        .receiver("other.example.com", "93.184.215.15")
        .await;
    let (_server, mut amira) = shop(&internet).await;
    let mut page = add(&mut amira, "On call", HOOK).await;
    for status in [301, 302, 303, 307, 308] {
        receiver.reply(&format!(
            "HTTP/1.1 {status} Moved\r\nLocation: https://other.example.com/\r\nContent-Length: 0\r\n\r\n"
        ));
        page = amira.submit(&page, "Send test", &[]).await;
        page.shows(&format!(
            "The receiver sent Warder on to another address (status {status}), and Warder does not follow."
        ));
        assert!(!page.html.contains("other.example.com"));
        receiver.next().await;
    }
    assert!(receiver.is_empty() && other.is_empty());
    assert_eq!(internet.looked_up(), ["hooks.example.com"; 5]);
}

#[tokio::test]
async fn nothing_of_an_answer_is_shown_but_its_status() {
    let internet = Internet::new();
    let mut receiver = internet.receiver("hooks.example.com", PUBLIC).await;
    let (_server, mut amira) = shop(&internet).await;
    let mut page = add(&mut amira, "On call", HOOK).await;
    let no_answer = "The receiver did not give a valid answer.";
    for (answer, said) in [
        (
            "HTTP/1.1 404 inner-text\r\nX-A: inner-text\r\nContent-Length: 10\r\n\r\ninner-text",
            "The receiver refused it with the status 404.",
        ),
        (
            "HTTP/1.1 500 inner-text\r\n\r\ninner-text",
            "The receiver refused it with the status 500.",
        ),
        // The body never comes, and is not waited for.
        (
            "HTTP/1.1 200 inner-text\r\nContent-Length: 10\r\n\r\n",
            DELIVERED,
        ),
        ("220 inner-text ESMTP\r\n", no_answer),
        ("HTTP/1.1 inner-text\r\n\r\n", no_answer),
    ] {
        receiver.reply(answer);
        page = amira.submit(&page, "Send test", &[]).await;
        page.shows(said);
        assert!(!page.html.contains("inner-text"), "{}", page.html);
        receiver.next().await;
    }

    let long = format!("HTTP/1.1 200 OK\r\nX-A: {}\r\n\r\n", "a".repeat(20_000));
    receiver.reply(&long);
    page = amira.submit(&page, "Send test", &[]).await;
    page.shows(no_answer);
    receiver.next().await;
    // Time stands still, so each of these ends because enough was read.
    receiver.reply_without_end("HTTP/1.1 200 OK\r\n", "X-A: inner-text\r\n");
    page = amira.submit(&page, "Send test", &[]).await;
    page.shows(no_answer);
    receiver.reply_without_end("HTTP/1.1 200 OK\r\nX-A: ", "inner-text");
    page = amira.submit(&page, "Send test", &[]).await;
    page.shows(no_answer);
    receiver.reply_without_end("HTTP/1.1 200 OK\r\n\r\n", "inner-text");
    page = amira.submit(&page, "Send test", &[]).await;
    page.shows(DELIVERED);
}

/// Presses "Send test" on `page` and lets the 3 seconds pass in which the browser waits. What hangs goes on.
async fn start_test(server: &TestServer, browser: &Browser, page: &Page) -> Page {
    let (action, fields) = page.form("Send test");
    let mut browser = browser.clone();
    let pressed = tokio::spawn(async move { browser.post(&action, &fields).await });
    let both_wait = async {
        while server.clock.deadlines().len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(both_wait).await;
    server.clock.advance(Duration::from_secs(3));
    soon(pressed).await.unwrap()
}

#[tokio::test]
async fn an_attempt_has_ten_seconds_wherever_it_hangs() {
    let mut answers = vec!["", "HTTP/1.1 200 OK\r\nX-A: "];
    let steps = [Some(Step::LookUp), Some(Step::Connect), Some(Step::Encrypt)];
    for step in steps.into_iter().chain([None, None]) {
        let internet = Internet::new();
        let receiver = internet.receiver("hooks.example.com", PUBLIC).await;
        match step {
            Some(step) => internet.hang(step),
            None => receiver.reply(answers.pop().unwrap()),
        }
        let (server, mut amira) = shop(&internet).await;
        let page = add(&mut amira, "On call", HOOK).await;

        let waiting = start_test(&server, &amira, &page).await;
        waiting.shows("The test is being sent.");
        server.clock.advance(Duration::from_millis(6_999));
        tokio::time::sleep(Duration::from_millis(50)).await;
        amira.open(PAGE).await.shows("The test is being sent.");
        server.clock.advance(Duration::from_millis(1));
        let said = "The receiver took longer than 10 seconds.";
        open_until_it_shows(&mut amira, PAGE, said).await;
        assert_eq!(server.clock.deadlines(), [], "{step:?}");
        assert_eq!(internet.looked_up().len(), 1, "{step:?}");
    }
}

#[tokio::test]
async fn one_test_at_a_time_is_sent_to_a_channel_and_a_change_ends_it() {
    let internet = Internet::new();
    let mut receiver = internet.receiver("hooks.example.com", PUBLIC).await;
    receiver.reply("");
    let (server, mut amira) = shop(&internet).await;
    let page = add(&mut amira, "On call", HOOK).await;
    let waiting = start_test(&server, &amira, &page).await;
    receiver.next().await;
    // Pressed again, it waits for the same one.
    start_test(&server, &amira, &page).await;
    assert!(receiver.is_empty());

    let off = amira.submit(&waiting, "Turn off", &[]).await;
    off.shows("was interrupted.");
    receiver.reply("HTTP/1.1 200 OK\r\n\r\n");
    let on = amira.submit(&off, "Turn on", &[]).await;
    let tested = amira.submit(&on, "Send test", &[]).await;
    tested.shows("The test was delivered");
    receiver.next().await;

    // What comes of a test is not said of another address.
    receiver.reply("");
    start_test(&server, &amira, &page).await;
    receiver.next().await;
    let typed = [("address", "https://new.example.com/")];
    let saved = amira.submit(&page, "Save Channel", &typed).await;
    saved.shows("Not tested yet.");
    server.clock.advance(Duration::from_secs(10));
    tokio::time::sleep(Duration::from_millis(50)).await;
    amira.open(PAGE).await.shows("Not tested yet.");

    // A restart ends it, too.
    let typed = [("address", HOOK)];
    let page = amira.submit(&saved, "Save Channel", &typed).await;
    start_test(&server, &amira, &page).await;
    receiver.next().await;
    let server = server.stop().await.start().await;
    let mut amira = amira.on(&server);
    amira.open(PAGE).await.shows("was interrupted.");
    assert!(receiver.is_empty());
}

#[tokio::test]
async fn what_a_channel_connects_to_is_never_shown_again() {
    let internet = Internet::new();
    let (_server, mut amira) = shop(&internet).await;
    let added = add(&mut amira, "On call", HOOK).await;
    let first = secret(&added);
    let renewed = amira.submit(&added, "Make new secret", &[]).await;
    let second = secret(&renewed);
    let mut pages = vec![amira.submit(&renewed, "Send test", &[]).await];
    pages.push(amira.submit(&renewed, "Save Channel", &[]).await);
    pages.push(
        amira
            .submit(&renewed, "Save Channel", &[("name", "")])
            .await,
    );
    pages.push(amira.submit(&renewed, "Turn off", &[]).await);
    pages.push(add(&mut amira, "Other", "").await);
    pages.push(amira.open("/projects/1/settings").await);
    pages.push(amira.open(PAGE).await);
    for page in &pages {
        for private in [&first, &second, "hooks.example.com", "4f9a", "s3cr3t-token"] {
            assert!(
                !page.html.contains(private),
                "{private} on {}",
                page.address
            );
        }
    }
    for page in [&added, &renewed] {
        assert!(!page.html.contains("hooks.example.com"));
    }
}

/// The real network, as far as this computer, and the settings as the Operator gives them.
#[tokio::test]
async fn the_binary_takes_the_operators_settings_and_logs_nothing_secret() {
    let internet = Internet::new();
    let mut receiver = internet
        .receiver_at("127.0.0.1:443", Some("localhost"))
        .await;
    let port = receiver.address.port();
    let directory = tempfile::tempdir().unwrap();
    let trusted = directory.path().join("trusted.pem");
    fs::write(&trusted, internet.trusted()).unwrap();
    let data_dir = directory.path().join("data");
    let hosts = format!("localhost:{port}=127.0.0.1,::1");
    // Nobody is there, and nobody is asked.
    let proxy = "http://127.0.0.1:9";
    let common = [
        ("SSL_CERT_FILE", trusted.to_str().unwrap()),
        ("HTTPS_PROXY", proxy),
        ("https_proxy", proxy),
        ("ALL_PROXY", proxy),
    ];
    let hook = format!("https://localhost:{port}/in/4f9a?token=s3cr3t-token");
    let mut cookies = None;
    let mut secrets = vec!["4f9a".to_owned(), "s3cr3t-token".to_owned()];
    secrets.push(format!("localhost:{port}"));
    for (settings, said) in [
        (&[][..], BLOCKED),
        (
            &[("CHANNEL_HOSTS", hosts.as_str())],
            "The test was delivered",
        ),
        (
            &[("ONLY_CHANNEL_HOSTS", "true")],
            "this server sends only to hosts that are listed",
        ),
        (
            &[("CHANNEL_HOSTS", &hosts), ("ONLY_CHANNEL_HOSTS", "1")],
            "The test was delivered",
        ),
    ] {
        let settings = [&common[..], settings].concat();
        let warder = WarderProcess::start_with(&data_dir, &settings);
        let origin = warder.url("");
        let mut amira = Browser::at(origin.clone(), origin);
        match cookies.take() {
            Some(kept) => amira.cookies = kept,
            None => {
                let setup = amira.open("/setup").await;
                amira.submit(&setup, "Create Organisation", &AMIRA).await;
                create_project(&mut amira, "Shop").await;
                secrets.push(secret(&add(&mut amira, "On call", &hook).await));
            }
        }
        let page = amira.open(PAGE).await;
        let tested = amira.submit(&page, "Send test", &[]).await;
        assert!(tested.status == 200, "{}", tested.html);
        let row = open_until_it_shows(&mut amira, PAGE, said).await;
        if said.contains("delivered") {
            receiver.next().await;
        }
        let renewed = amira.submit(&row, "Make new secret", &[]).await;
        secrets.push(secret(&renewed));
        cookies = Some(amira.cookies);
        let exited = warder.stop();
        assert_eq!(exited.logged("tested a Channel"), 1);
        let log = format!("{:?}", exited.log);
        for private in &secrets {
            let key = private.trim_start_matches("whsec_");
            assert!(!log.contains(key), "{private} in {log}");
        }
    }
    assert!(receiver.is_empty());
}

#[tokio::test]
async fn settings_for_channels_that_make_no_sense_are_refused_at_the_start() {
    let directory = tempfile::tempdir().unwrap();
    let fine = [
        ("CHANNEL_HOSTS", ""),
        (
            "CHANNEL_HOSTS",
            " a.internal:443  b.internal:80=unencrypted ",
        ),
        ("CHANNEL_HOSTS", "[fd00::5]:443=fd00::5,unencrypted"),
        ("ONLY_CHANNEL_HOSTS", "false"),
    ];
    for setting in fine {
        let warder = WarderProcess::start_with(directory.path(), &[setting]);
        assert_eq!(get(warder.url("/up")).await.status(), 200);
        warder.stop();
    }
    for setting in [
        ("CHANNEL_HOSTS", "a.internal"),
        ("CHANNEL_HOSTS", "a.internal:0"),
        ("CHANNEL_HOSTS", "a.internal:https"),
        ("CHANNEL_HOSTS", "https://a.internal:443"),
        ("CHANNEL_HOSTS", "a.internal:443="),
        ("CHANNEL_HOSTS", "a.internal:443=10.0.0.0/8"),
        ("CHANNEL_HOSTS", "a.internal:443=plain"),
        ("CHANNEL_HOSTS", "a.internal:443,b.internal:443"),
        ("CHANNEL_HOSTS", "*:443"),
        ("ONLY_CHANNEL_HOSTS", "perhaps"),
    ] {
        let refused = WarderProcess::start_refused(directory.path(), &[setting]);
        assert_eq!(refused.status.code(), Some(2), "{setting:?}");
    }
}
