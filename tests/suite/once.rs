//! The image for ONCE, against ONCE's contract as its version 0.3.4 has it: HTTP on port 80, `/up`, all data in
//! `/storage`, its hooks, its environment, and new versions started beside the old one. `support::once` does what ONCE
//! does in Docker. The image is built from a release, as the release workflow builds it.
//!
//! They need Docker, so they run only when asked: `cargo test --locked once:: -- --ignored`.

use std::{fs, time::Duration};

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use serde_json::{Value, json};

use crate::{
    self_health::open_self_health,
    support::{
        browser::Browser,
        container::docker,
        linux::{arch, release},
        once::{HOST, Once, Settings, exec},
        people::set_up_in,
        sdk::{Sdk, create_project, dsn, event_id, open_until_it_shows},
        soon,
    },
};

/// The Owner's browser on the container that runs now, set up with a Project, and an SDK that sends to it.
async fn set_up(once: &Once, settings: &Settings) -> (Browser, Sdk) {
    let browser = Browser::at(once.app().url.clone(), settings.origin());
    let (mut browser, _) = set_up_in(browser, "").await;
    let page = create_project(&mut browser, "Checkout").await;
    (browser, sdk_on(once, settings, &page))
}

/// An SDK with the DSN that `page` shows, which reaches the container that runs now.
fn sdk_on(once: &Once, settings: &Settings, page: &crate::support::browser::Page) -> Sdk {
    let dsn = dsn(page).expect("a DSN");
    let address = once.app().url.strip_prefix("http://").unwrap();
    let origin = settings.origin();
    let (scheme, host) = origin.split_once("://").unwrap();
    let dsn = dsn.replacen(scheme, "http", 1).replacen(host, address, 1);
    Sdk::with_dsn(&dsn)
}

fn log_lines(log: &str) -> Vec<Value> {
    let lines = log.lines().filter(|line| line.starts_with('{'));
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_image_serves_http_on_port_80_keeps_all_in_storage_and_leaves_tls_and_backups_to_once()
{
    let mut once = Once::new();
    // With TLS, which ONCE's proxy serves: the base URL is https, and Warder must still serve plain HTTP.
    let settings = Settings::default();
    once.deploy(&settings).await;
    let (mut browser, sdk) = set_up(&once, &settings).await;
    sdk.capture(&event_id(1), &json!({ "message": "Card declined" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "Card declined").await;

    let log = log_lines(&once.log());
    let listening: Vec<_> = log
        .iter()
        .filter(|line| line["fields"]["message"] == "listening")
        .collect();
    assert_eq!(listening.len(), 1, "{log:#?}");
    assert_eq!(listening[0]["fields"]["address"], "0.0.0.0:80");
    assert!(listening[0]["fields"].get("redirects_from").is_none());

    // ONCE takes the backups, and Warder none of its own.
    let health = open_self_health(&mut browser).await;
    let backups = health.section("Backups").unwrap();
    assert!(
        backups.contains("None is taken every day, as something else takes them."),
        "{backups}"
    );

    // Nothing is written outside the volume, which has it all.
    assert_eq!(once.changed_outside_volumes(), Vec::<String>::new());
    let container = &once.app().container;
    let stored = docker(&["exec", container, "ls", "/storage"]);
    assert!(stored.contains("warder.sqlite3"), "{stored}");

    // It runs as a user of its own, and the binary is the release's.
    let status = docker(&["exec", container, "cat", "/proc/1/status"]);
    let uid = status
        .lines()
        .find(|line| line.starts_with("Uid:"))
        .unwrap();
    assert_eq!(uid.split_whitespace().nth(1), Some("10001"), "{uid}");
    let sums = fs::read_to_string(release().join("SHA256SUMS")).unwrap();
    let name = format!("warder-linux-{}", arch());
    let released = sums.lines().find(|line| line.ends_with(&name)).unwrap();
    let released = released.split_whitespace().next().unwrap();
    let in_image = docker(&["exec", container, "sha256sum", "/usr/local/bin/warder"]);
    assert_eq!(in_image.split_whitespace().next(), Some(released));

    // The certificate authorities of the system, for mail servers and Channels.
    assert!(exec(
        container,
        &["test", "-s", "/etc/ssl/certs/ca-certificates.crt"]
    ));
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_update_starts_beside_the_old_container_which_hands_over_all_it_took() {
    let mut once = Once::new();
    let settings = Settings::default();
    once.deploy(&settings).await;
    let (browser, sdk) = set_up(&once, &settings).await;
    sdk.capture(&event_id(1), &json!({ "message": "Before the update" }))
        .await;

    // As for a new version, or new settings: the old container runs until the new one answers /up.
    let old = once.app().container.clone();
    once.deploy(&settings).await;
    let new = &once.app().container;
    assert_ne!(new, &old);
    let log = log_lines(&once.log());
    let took_over = log.iter().any(|line| {
        line["fields"]["message"]
            == "taking the data directory over from the server that runs on it"
    });
    assert!(took_over, "{log:#?}");

    let mut browser = browser.moved_to(once.app().url.clone(), settings.origin());
    open_until_it_shows(&mut browser, "/projects/1/issues", "Before the update").await;
    let settings_page = browser.open("/projects/1/settings").await;
    let sdk = sdk_on(&once, &settings, &settings_page);
    sdk.capture(&event_id(2), &json!({ "message": "After the update" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "After the update").await;
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_backup_taken_while_sdks_send_restores_with_notifications_muted() {
    let mut once = Once::new();
    let settings = Settings::default();
    once.deploy(&settings).await;
    let (browser, sdk) = set_up(&once, &settings).await;
    sdk.capture(&event_id(1), &json!({ "message": "Card declined" }))
        .await;
    let mut on_old = browser.moved_to(once.app().url.clone(), settings.origin());
    open_until_it_shows(&mut on_old, "/projects/1/issues", "Card declined").await;

    // SDKs go on sending while ONCE copies the volume.
    let sending = tokio::spawn(async move {
        for number in 2.. {
            let message = json!({ "message": format!("Sent while backing up {number}") });
            let answer = sdk.send(crate::support::sdk::envelope(&event_id(number), &message));
            if answer.await.status != 200 {
                return;
            }
        }
    });
    let kept = tempfile::tempdir().unwrap();
    let backup = once.backup(kept.path());
    sending.abort();

    once.remove_with_data();
    if let Err(error) = once.restore(&backup, &settings).await {
        panic!("the hook after the restore failed: {error}");
    }
    let mut browser = browser.moved_to(once.app().url.clone(), settings.origin());
    open_until_it_shows(&mut browser, "/projects/1/issues", "Card declined").await;
    let health = open_self_health(&mut browser).await;
    health.shows("<b>Needs attention.</b> All Notifications are muted.</p>");
    // What the hook made to restore from is gone.
    let stored = docker(&["exec", &once.app().container, "ls", "/storage/backups"]);
    assert_eq!(stored, "");
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_mail_server_of_onces_email_settings_sends_over_tls_that_the_system_trusts() {
    let mut once = Once::new();
    let key = KeyPair::generate().unwrap();
    let mut authority = CertificateParams::default();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let trusted = authority.self_signed(&key).unwrap().pem();
    let authority = Issuer::new(authority, key);
    let key = KeyPair::generate().unwrap();
    let params = CertificateParams::new(["mail.example.test".to_owned()]).unwrap();
    let certificate = params.signed_by(&key, &authority).unwrap();
    let files = tempfile::tempdir().unwrap();
    fs::write(files.path().join("certificate.pem"), certificate.pem()).unwrap();
    fs::write(files.path().join("key.pem"), key.serialize_pem()).unwrap();
    fs::write(files.path().join("trusted.pem"), &trusted).unwrap();

    // Mailpit takes any password, and only after STARTTLS.
    let mail = docker(&[
        "create",
        &format!("--network={}", once.network),
        "--network-alias=mail.example.test",
        "--publish=127.0.0.1::8025",
        "--env=MP_SMTP_TLS_CERT=/certificates/certificate.pem",
        "--env=MP_SMTP_TLS_KEY=/certificates/key.pem",
        "--env=MP_SMTP_REQUIRE_STARTTLS=true",
        "--env=MP_SMTP_AUTH_ACCEPT_ANY=true",
        MAILPIT,
    ]);
    once.add(mail.clone());
    let certificates = files.path().to_str().unwrap().to_owned() + "/.";
    docker(&["cp", &certificates, &format!("{mail}:/certificates")]);
    docker(&["start", &mail]);
    let mailbox = format!(
        "http://{}/api/v1/messages",
        docker(&["port", &mail, "8025/tcp"])
    );

    // The system's certificate authorities, with that of the test in their place.
    let mut settings = Settings {
        smtp: Some([
            "mail.example.test".to_owned(),
            "1025".to_owned(),
            "warder".to_owned(),
            "a-password".to_owned(),
            format!("warder@{HOST}"),
        ]),
        ..Settings::default()
    };
    once.deploy(&Settings::default()).await;
    let trusted_in = "/storage/trusted.pem";
    let container = &once.app().container;
    docker(&[
        "cp",
        files.path().join("trusted.pem").to_str().unwrap(),
        &format!("{container}:{trusted_in}"),
    ]);
    settings
        .env
        .push(("SSL_CERT_FILE".to_owned(), trusted_in.to_owned()));
    // New settings, as from ONCE's Email screen, deploy it again.
    once.deploy(&settings).await;
    let browser = Browser::at(once.app().url.clone(), settings.origin());
    let (mut browser, _) = set_up_in(browser, "").await;
    let members = browser.open("/members").await;
    let fields = [("email", "jo@example.com"), ("role", "viewer")];
    browser.submit(&members, "Send Invitation", &fields).await;

    let client = reqwest::Client::new();
    let arrived = soon(async {
        loop {
            let answer = client.get(&mailbox).send().await.unwrap();
            let messages: Value = serde_json::from_str(&answer.text().await.unwrap()).unwrap();
            if let Some(message) = messages["messages"].as_array().and_then(|it| it.first()) {
                return message.clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert_eq!(arrived["To"][0]["Address"], "jo@example.com");
    assert_eq!(arrived["From"]["Address"], format!("warder@{HOST}"));
}

/// A mail server for tests, which shows what it took through an API.
const MAILPIT: &str =
    "axllent/mailpit:v1.27@sha256:e22dce5b36f93c77082e204a3942fb6b283b7896e057458400a4c88344c3df68";
