//! Email, and the link to set a new password that Warder sends by it.

use std::time::Duration;

use crate::support::{
    browser::{Browser, Page},
    get,
    mail::{self, Email, Encryption, MailServer, SIGNS_IN},
    people::{PASSWORD, accept, set_up, set_up_in},
    process::{Exited, WARDER, WarderProcess, command},
    sdk::{Sdk, event_id, open_until_it_shows},
    server::TestServer,
    soon,
};

const AMIRA: &str = "amira@example.com";
const BILAL: &str = "bilal@example.com";
const NEW_PASSWORD: &str = "a new battery staple";

/// Asks for a link from the page to sign in, as someone who has forgotten their password.
async fn ask(server: &TestServer, email: &str) -> Page {
    let mut browser = Browser::new(server);
    let sign_in = format!("{}/sign-in", server.base_path());
    let sign_in = browser.open(&sign_in).await;
    let forgot = sign_in.link("Forgot your password?").unwrap();
    let page = browser.open(&forgot).await;
    let fields = [("email", email)];
    browser.submit(&page, "Email me a link", &fields).await
}

/// Opens the link in a browser of its own, and sets the new password.
async fn use_link(server: &TestServer, email: &Email) -> (Browser, Page) {
    let link = email.link();
    let address = link.strip_prefix(server.origin()).unwrap();
    let mut browser = Browser::new(server);
    let page = browser.open(address).await;
    page.shows(&email.recipient);
    let fields = [("password", NEW_PASSWORD)];
    let page = browser.submit(&page, "Set password", &fields).await;
    (browser, page)
}

async fn sign_in(server: &TestServer, email: &str, password: &str) -> Page {
    let mut browser = Browser::new(server);
    let page = browser.open("/sign-in").await;
    let fields = [("email", email), ("password", password)];
    browser.submit(&page, "Sign in", &fields).await
}

#[tokio::test]
async fn a_user_sets_a_new_password_through_a_link_in_an_email() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut signed_in, _) = set_up(&server).await;

    let answer = ask(&server, " Amira@example.com").await;
    answer.shows("Check your email");
    let email = mail.next().await;
    assert_eq!(
        (&*email.sender, &*email.recipient),
        ("warder@example.com", AMIRA)
    );
    assert_eq!((&*email.from, &*email.to), ("warder@example.com", AMIRA));
    assert_eq!(email.subject, "Reset your Warder password");
    assert_eq!(email.date, "2030-01-01T00:00:00Z");
    assert!(email.raw.contains("\r\nAuto-Submitted: auto-generated\r\n"));
    // Nothing has changed yet.
    assert_eq!(signed_in.open("/").await.address, "/");
    sign_in(&server, AMIRA, PASSWORD).await.shows("Amira Khan");

    let (mut browser, page) = use_link(&server, &email).await;

    // Everyone signs in again, this browser too.
    page.shows_heading("Sign in");
    page.shows("Password changed");
    assert_eq!(browser.open("/").await.address, "/sign-in");
    assert_eq!(signed_in.open("/").await.address, "/sign-in");
    assert_eq!(sign_in(&server, AMIRA, PASSWORD).await.status, 422);
    let fields = [("email", AMIRA), ("password", NEW_PASSWORD)];
    let dashboard = browser.submit(&page, "Sign in", &fields).await;
    dashboard.shows("Amira Khan");
}

/// Someone else's guesses can make a User wait to sign in. A new password lets them in at once.
#[tokio::test]
async fn a_new_password_ends_the_wait_after_wrong_ones() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;
    for _ in 0..10 {
        assert_eq!(sign_in(&server, AMIRA, "a guess").await.status, 422);
    }
    assert_eq!(sign_in(&server, AMIRA, PASSWORD).await.status, 429);

    ask(&server, AMIRA).await.shows("Check your email");
    use_link(&server, &mail.next().await).await;
    sign_in(&server, AMIRA, NEW_PASSWORD)
        .await
        .shows("Amira Khan");
}

#[track_caller]
fn has_ended(page: &Page) {
    assert_eq!(page.status, 410, "{}", page.html);
    assert!(page.html.contains("This link does not work any more"));
}

#[tokio::test]
async fn the_link_works_once_and_for_one_hour() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;
    ask(&server, AMIRA).await;
    ask(&server, AMIRA).await;
    let (used, other) = (mail.next().await, mail.next().await);
    assert_ne!(used.link(), other.link());
    assert_ne!(used.id, other.id);

    use_link(&server, &used).await.1.shows("Password changed");
    let mut browser = Browser::new(&server);
    for email in [used, other] {
        let link = email.link();
        has_ended(
            &browser
                .open(link.strip_prefix(server.origin()).unwrap())
                .await,
        );
    }

    ask(&server, AMIRA).await;
    let link = mail.next().await.link();
    let address = link.strip_prefix(server.origin()).unwrap();
    server.clock.advance(Duration::from_secs(60 * 60 - 1));
    let page = browser.open(address).await;
    page.shows("Set a new password");
    server.clock.advance(Duration::from_secs(1));
    has_ended(&browser.open(address).await);
    let fields = [("password", "mallory's password")];
    has_ended(&browser.submit(&page, "Set password", &fields).await);
    sign_in(&server, AMIRA, NEW_PASSWORD)
        .await
        .shows("Amira Khan");
}

#[tokio::test]
async fn an_unknown_address_gets_the_same_answer_and_no_email() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;

    let unknown = ask(&server, "nobody@example.com").await;
    let known = ask(&server, AMIRA).await;

    assert_eq!((unknown.status, known.status), (200, 200));
    let without = |page: &Page, email: &str| {
        let token = page.field("form_token").attributes["value"].clone();
        page.html.replace(email, "").replace(&token, "")
    };
    assert_eq!(
        without(&unknown, "nobody@example.com"),
        without(&known, AMIRA)
    );
    // They go out in the order in which they were asked for.
    assert_eq!(mail.next().await.recipient, AMIRA);
    assert!(mail.is_empty());
}

#[tokio::test]
async fn what_is_not_an_address_is_said_to_be_wrong() {
    let mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;
    for typed in ["", "amira", "amira@example.com\r\nBcc: mallory@example.com"] {
        let page = ask(&server, typed).await;
        assert_eq!(page.status, 422, "{typed:?}");
        assert!(page.html.contains("Enter an email address"));
    }
}

#[tokio::test]
async fn a_user_has_at_most_five_links_at_a_time() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut owner, _) = set_up(&server).await;
    let members = owner.open("/members").await;
    let fields = [("email", BILAL), ("role", "viewer")];
    owner.submit(&members, "Send Invitation", &fields).await;
    let invitation = mail.next().await.link();
    let invitation = invitation.strip_prefix(server.origin()).unwrap();
    accept(&server, invitation, "Bilal Aziz").await;

    // Nobody can fill someone else's mailbox.
    for _ in 0..7 {
        ask(&server, AMIRA).await.shows("Check your email");
    }
    ask(&server, BILAL).await;
    for _ in 0..5 {
        assert_eq!(mail.next().await.recipient, AMIRA);
    }
    assert_eq!(mail.next().await.recipient, BILAL);

    server.clock.advance(Duration::from_secs(60 * 60));
    ask(&server, AMIRA).await;
    assert_eq!(mail.next().await.recipient, AMIRA);
}

#[tokio::test]
async fn a_reset_never_changes_a_role() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;
    // With no Owner left, recovery from the server would make her one.
    let server = server.stop().await.with_role("admin").await.start().await;
    ask(&server, AMIRA).await;
    use_link(&server, &mail.next().await).await;
    let dashboard = sign_in(&server, AMIRA, NEW_PASSWORD).await;
    dashboard.shows_role("Admin");
}

#[tokio::test]
async fn the_link_leads_to_the_base_url() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail_at(&mail, "https://example.com/tools/warder").await;
    set_up(&server).await;
    ask(&server, AMIRA).await;
    let email = mail.next().await;
    let link = email.link();
    assert!(
        link.starts_with("https://example.com/tools/warder/password/"),
        "{link}"
    );
    assert!(email.text.contains("https://example.com/tools/warder/\r\n"));
    assert_eq!(email.client, "example.com");
    let (_, page) = use_link(&server, &email).await;
    assert!(page.address.starts_with("/tools/warder/sign-in"));
}

#[tokio::test]
async fn without_a_mail_server_the_pages_say_how_to_get_back_in() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let mut browser = Browser::new(&server);

    let sign_in = browser.open("/sign-in").await;
    sign_in.shows("warder recover");
    assert_eq!(sign_in.link("Forgot your password?"), None);
    // Someone may have kept the address.
    let page = browser.open("/password").await;
    page.shows("warder recover");
    assert!(!page.offers("Email me a link"));
    let (_, mut fields) = sign_in.form("Sign in");
    fields.insert("email".to_owned(), AMIRA.to_owned());
    let page = browser.post("/password", &fields).await;
    page.shows("warder recover");
}

#[tokio::test]
async fn a_mail_server_that_hangs_holds_up_nothing_else() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut browser, dashboard) = set_up(&server).await;
    let fields = [("name", "Checkout")];
    let project = browser.submit(&dashboard, "Create Project", &fields).await;

    for step in ["CONNECT", "RCPT", "."] {
        mail.hang(step);
        // Time stands still, so all of this is done while the mail server is waited for.
        ask(&server, AMIRA).await.shows("Check your email");
        let started_at = server.clock.now();
        let gives_up_at = soon(server.clock.next_deadline()).await;
        assert_eq!(gives_up_at, started_at + Duration::from_secs(10));
        mail.until_hanging().await;
        ask(&server, "nobody@example.com")
            .await
            .shows("Check your email");
        ask(&server, AMIRA).await.shows("Check your email");
        sign_in(&server, AMIRA, PASSWORD).await.shows("Amira Khan");
        let event = serde_json::json!({ "message": format!("It broke at {step}") });
        let id = event_id(step.len());
        Sdk::new(&project).capture(&id, &event).await;
        let issues = "/projects/1/issues";
        open_until_it_shows(&mut browser, issues, &format!("It broke at {step}")).await;
        assert!(mail.is_empty());

        // The next one has its turn after 10 seconds.
        mail.recover();
        server.clock.advance(Duration::from_secs(10));
        assert_eq!(mail.next().await.recipient, AMIRA);
        server.clock.advance(Duration::from_secs(60 * 60));
    }
}

#[tokio::test]
async fn a_mail_server_that_hangs_holds_up_a_stop_for_five_seconds_only() {
    let mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;
    mail.hang("CONNECT");
    ask(&server, AMIRA).await;
    soon(server.clock.next_deadline()).await;
    let clock = server.clock.clone();

    let stopping = tokio::spawn(server.stop());
    let five_seconds = clock.now() + Duration::from_secs(5);
    soon(async {
        while clock.next_deadline().await != five_seconds {
            tokio::task::yield_now().await;
        }
    })
    .await;
    clock.advance(Duration::from_secs(5));
    soon(stopping).await.unwrap();
}

#[tokio::test]
async fn an_email_that_was_asked_for_is_sent_before_the_server_stops() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    set_up(&server).await;
    for _ in 0..3 {
        ask(&server, AMIRA).await;
    }
    server.stop().await;
    for _ in 0..3 {
        assert_eq!(mail.next().await.recipient, AMIRA);
    }
}

/// Sets Warder up as a process that sends through `mail`.
async fn set_up_process(data_dir: &std::path::Path, mail: &MailServer) -> WarderProcess {
    let certificate = data_dir.with_extension("pem");
    std::fs::write(&certificate, &mail.certificate).unwrap();
    let settings = mail.settings();
    let mut settings: Vec<_> = settings
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    settings.push(("SSL_CERT_FILE", certificate.to_str().unwrap()));
    let warder = WARDER.start_with(data_dir, &settings);
    set_up_in(Browser::at(warder.url(""), warder.url("")), "").await;
    warder
}

async fn ask_process(warder: &WarderProcess) {
    let mut browser = Browser::at(warder.url(""), warder.url(""));
    let page = browser.open("/password").await;
    let fields = [("email", AMIRA)];
    let answer = browser.submit(&page, "Email me a link", &fields).await;
    answer.shows("Check your email");
}

/// Fails the test if the log has the password for the mail server in any form.
#[track_caller]
pub fn keeps_the_password(exited: &Exited) {
    let log = format!("{:?}", exited.log);
    assert!(
        !log.contains(mail::PASSWORD) && !log.contains(SIGNS_IN),
        "{log}"
    );
}

#[tokio::test]
async fn the_connection_is_encrypted_before_warder_signs_in() {
    // The fake one takes no email from anyone else.
    for encryption in [Encryption::StartTls, Encryption::Tls] {
        let directory = tempfile::tempdir().unwrap();
        let mut mail = MailServer::start_with(encryption);
        let warder = set_up_process(&directory.path().join("data"), &mail).await;
        ask_process(&warder).await;
        let email = mail.next().await;
        assert!(email.link().starts_with(&warder.url("/password/")));
        let exited = warder.stop();
        assert_eq!(exited.logged("sent an email"), 1);
        keeps_the_password(&exited);
        let token = email.link().rsplit_once('/').unwrap().1.to_owned();
        assert!(!format!("{:?}", exited.log).contains(&token));
    }
}

#[tokio::test]
async fn a_mail_server_with_an_unknown_certificate_or_no_encryption_gets_nothing() {
    for (encryption, offer) in [
        (Encryption::Tls, None),
        (Encryption::StartTls, None),
        // As someone in between would answer, to read along.
        (Encryption::StartTls, Some("250 AUTH PLAIN")),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut mail = MailServer::start_with(encryption);
        match offer {
            Some(offer) => mail.reply("EHLO", offer),
            None => mail.certificate = MailServer::start().certificate,
        }
        let warder = set_up_process(&directory.path().join("data"), &mail).await;
        ask_process(&warder).await;
        let exited = warder.stop();
        assert_eq!(exited.logged("an email was not sent"), 1);
        keeps_the_password(&exited);
        assert!(mail.is_empty());
        assert!(!mail.was_told("AUTH") && !mail.was_told("MAIL"));
    }
}

#[tokio::test]
async fn the_log_says_why_an_email_was_not_sent_but_repeats_nothing_secret() {
    let echo = format!("AUTH PLAIN {SIGNS_IN} {}", mail::PASSWORD);
    for (command, reply, expected) in [
        (
            "AUTH",
            format!("535 5.7.8 {echo}"),
            "the sign-in: 535 5.7.8",
        ),
        ("AUTH", format!("500 {echo}"), "the sign-in: 500"),
        ("AUTH", echo.clone(), "the sign-in was not understood"),
        ("RCPT", format!("550 5.1.1 {echo}"), "the email: 550 5.1.1"),
        (".", format!("451 {echo}"), "the email: 451"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mail = MailServer::start_with(Encryption::Tls);
        mail.reply(command, &reply);
        let warder = set_up_process(&directory.path().join("data"), &mail).await;
        ask_process(&warder).await;
        let exited = warder.stop();
        let mut log = exited.log.iter();
        let failed = log.find(|entry| entry["fields"]["message"] == "an email was not sent");
        let failed = failed.unwrap_or_else(|| panic!("{:?}", exited.log));
        let error = failed["fields"]["error"].as_str().unwrap();
        assert!(error.ends_with(expected), "{error}");
        assert_eq!(failed["fields"]["to"], AMIRA);
        keeps_the_password(&exited);
    }
}

#[tokio::test]
async fn settings_for_email_that_cannot_work_are_refused_at_the_start() {
    let right = [
        ("SMTP_ADDRESS", "smtp.example.com"),
        ("SMTP_PORT", "587"),
        ("SMTP_USERNAME", "warder"),
        ("SMTP_PASSWORD", mail::PASSWORD),
        ("MAILER_FROM_ADDRESS", "Warder <warder@example.com>"),
    ];
    let directory = tempfile::tempdir().unwrap();
    WARDER.start_with(directory.path(), &right).stop();
    // As ONCE passes those that nobody filled in.
    let empty = right.map(|(name, _)| (name, ""));
    let warder = WARDER.start_with(directory.path(), &empty);
    assert_eq!(get(warder.url("/up")).await.status(), 200);
    warder.stop();

    for (name, value, said) in [
        ("SMTP_ADDRESS", "", "SMTP_ADDRESS is not set"),
        (
            "SMTP_ADDRESS",
            "smtp.example.com:587",
            "SMTP_ADDRESS is not right",
        ),
        ("SMTP_PORT", "mail", "SMTP_PORT is not right"),
        ("SMTP_PORT", "0", "SMTP_PORT is not right"),
        ("SMTP_SECURITY", "ssl", "SMTP_SECURITY is not right"),
        (
            "SMTP_SECURITY",
            "none",
            "SMTP_PASSWORD would be sent unencrypted",
        ),
        ("SMTP_USERNAME", "", "SMTP_USERNAME is not set"),
        ("SMTP_PASSWORD", "", "SMTP_PASSWORD is not set"),
        ("MAILER_FROM_ADDRESS", "", "MAILER_FROM_ADDRESS is not set"),
        (
            "MAILER_FROM_ADDRESS",
            "warder",
            "MAILER_FROM_ADDRESS is not right",
        ),
    ] {
        let settings = [&right[..], &[(name, value)]].concat();
        let exited = WARDER.start_refused(directory.path(), &settings);
        assert!(!exited.status.success(), "{name}={value}");
        let error = exited.log.last().unwrap()["fields"]["error"].to_string();
        assert!(error.contains(said), "{name}={value}: {error}");
        keeps_the_password(&exited);
    }
}

#[tokio::test]
async fn the_help_names_the_settings_for_email_but_not_the_password() {
    let directory = tempfile::tempdir().unwrap();
    let settings = [("SMTP_PASSWORD", mail::PASSWORD)];
    let help = command(directory.path(), &["--help"], &settings).await;
    let help = str::from_utf8(&help.stdout).unwrap();
    assert!(help.contains("SMTP_PASSWORD"), "{help}");
    assert!(!help.contains(mail::PASSWORD), "{help}");
}
