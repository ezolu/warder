//! The mail server that an Operator sets in Settings, and the one in the server's environment (ADRs 0033 and 0034). Who
//! may set it where there is one Organisation is in `roles.rs`.

use std::{fs, sync::Arc};

use warder::extension::NoExtension;

use crate::{
    backups::{back_up, files_in},
    organisations::new_owner,
    resetting::keeps_the_password,
    support::{
        browser::{Browser, Page},
        extension::TestExtension,
        mail::{self, Encryption, MailServer, SIGNS_IN},
        people::{set_up, set_up_in, sign_in},
        process::WARDER,
        sdk::{Sdk, create_project, event_id, open_until_it_shows},
        server::TestServer,
    },
};

const SETTINGS: &str = "/organisation/settings";
const SAVE: &str = "Save mail server";
const PASSWORD: &str = "a made-up password";

/// What is typed for a mail server that asks for a password. Nothing connects to it.
const TYPED: [(&str, &str); 6] = [
    ("host", "smtp.example.com"),
    ("port", "587"),
    ("security", "starttls"),
    ("username", "warder"),
    ("password", PASSWORD),
    ("from", "warder@example.com"),
];

fn key(of: &str) -> String {
    of.repeat(64)
}

async fn start() -> TestServer {
    TestServer::start_with_key(&key("k"), Arc::new(NoExtension)).await
}

async fn save(browser: &mut Browser, typed: &[(&str, &str)]) -> Page {
    let page = browser.open(SETTINGS).await;
    browser.submit(&page, SAVE, typed).await
}

/// Has Warder send through `mail`, which asks for no password.
async fn save_server(browser: &mut Browser, mail: &MailServer) {
    let port = mail.address().port().to_string();
    let typed = [
        ("host", "127.0.0.1"),
        ("port", &port),
        ("security", "none"),
        ("from", "warder@example.com"),
    ];
    assert_eq!(save(browser, &typed).await.status, 200);
}

/// Asks for a link to set a new password, which only comes by email.
async fn ask_for_a_link(server: &TestServer) {
    let mut visitor = Browser::new(server);
    let page = visitor.open("/password").await;
    let fields = [("email", "amira@example.com")];
    visitor.submit(&page, "Email me a link", &fields).await;
}

/// The parts of the Settings about email, as an Operator reads them.
async fn about_email(browser: &mut Browser) -> Page {
    let page = browser.open(SETTINGS).await;
    page.part_below("Email").expect("an Operator sees it")
}

#[tokio::test]
async fn with_many_organisations_only_an_operator_sets_it_and_only_in_the_operator_area() {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_key(&key("k"), extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let owner = new_owner("Bo Lind", "bo@example.com");
    let globex = core.create_organisation("Globex", owner).await.unwrap();
    let operator = acme.organisation_id;
    extension.name_operators(move |member| member.organisation_id == operator);
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;

    let offered = amira.open(SETTINGS).await;
    let (action, _) = offered.form(SAVE);
    for (browser, organisation) in [(&mut amira, &acme), (&mut bo, &globex)] {
        let prefix = format!("/o/{}", organisation.public_id);
        let own = browser.open(&format!("{prefix}{SETTINGS}")).await;
        own.shows("Two-factor sign-in");
        assert!(!own.has_field("host"), "{own}");
        let (_, token) = own.form("Require 2FA");
        let mut fields = token;
        fields.extend(TYPED.map(|(name, value)| (name.to_owned(), value.to_owned())));
        let sent = browser.post(&format!("{prefix}{action}"), &fields).await;
        assert_eq!(sent.status, 404);
    }
    let own = bo.open(&format!("/o/{}{SETTINGS}", globex.public_id)).await;
    let (_, mut fields) = own.form("Require 2FA");
    fields.extend(TYPED.map(|(name, value)| (name.to_owned(), value.to_owned())));
    for action in [
        action.clone(),
        format!("{action}/off"),
        format!("{action}/test"),
    ] {
        assert_eq!(bo.post(&action, &fields).await.status, 403, "{action}");
    }
    assert!(!core.can_email());

    let saved = amira.submit(&offered, SAVE, &TYPED).await;
    assert_eq!((saved.status, &saved.address[..]), (200, SETTINGS));
    assert!(core.can_email());
}

#[tokio::test]
async fn the_password_is_in_no_page_and_stored_only_encrypted() {
    let server = start().await;
    let (mut amira, _) = set_up(&server).await;
    // Refused, so that the form is drawn again with what was typed.
    let mut wrong = TYPED;
    wrong[1].1 = "0";
    let refused = save(&mut amira, &wrong).await;
    assert_eq!(refused.status, 422);
    assert!(!refused.html.contains(PASSWORD));

    let saved = save(&mut amira, &TYPED).await;
    assert!(saved.html.contains("smtp.example.com"), "{saved}");
    assert!(!saved.html.contains(PASSWORD));
    back_up(server.data_dir(), &[]).await;
    let files = files_in(server.data_dir());
    let holds = |text: &str| {
        let mut files = files.iter().filter(|it| it.is_file());
        files.any(|file| {
            let bytes = fs::read(file).unwrap();
            bytes.windows(text.len()).any(|it| it == text.as_bytes())
        })
    };
    assert!(holds("smtp.example.com"));
    assert!(!holds(PASSWORD));

    // The server's own is no more to be seen.
    let mut environment = MailServer::start().settings();
    environment.retain(|(name, _)| *name != "SMTP_SECURITY");
    environment.push(("SMTP_USERNAME", "someone".to_owned()));
    environment.push(("SMTP_PASSWORD", PASSWORD.to_owned()));
    let server = server.stop().await.with_smtp(environment).start().await;
    let mut amira = amira.on(&server);
    let page = about_email(&mut amira).await;
    page.shows("someone");
    assert!(!page.html.contains(PASSWORD));
}

#[tokio::test]
async fn a_saved_password_is_only_kept_for_the_same_server_and_user_and_never_sent_unencrypted() {
    let server = start().await;
    let (mut amira, _) = set_up(&server).await;
    save(&mut amira, &TYPED).await;
    for (name, value) in [
        ("host", "smtp.attacker.example"),
        ("port", "2525"),
        ("security", "tls"),
        ("username", "someone"),
    ] {
        let refused = save(&mut amira, &[(name, value)]).await;
        assert_eq!(refused.status, 422, "{name}");
        assert!(refused.is_wrong("password"), "{name}");
    }
    let unencrypted = [("security", "none"), ("password", PASSWORD)];
    let refused = save(&mut amira, &unencrypted).await;
    assert_eq!(refused.status, 422);
    assert!(refused.is_wrong("security"));
    let (_, kept) = amira.open(SETTINGS).await.form(SAVE);
    for (name, value) in TYPED.into_iter().filter(|(name, _)| *name != "password") {
        assert_eq!(kept[name], value, "{name}");
    }
    // The sender decides nothing about who gets it.
    let saved = save(&mut amira, &[("from", "errors@example.com")]).await;
    assert_eq!(saved.status, 200);
    about_email(&mut amira).await.shows_mark("On");
}

#[tokio::test]
async fn settings_in_the_environment_win_as_a_whole_and_what_was_saved_is_kept() {
    let (mut saved, mut environment) = (MailServer::start(), MailServer::start());
    let server = start().await;
    let (mut amira, _) = set_up(&server).await;
    save_server(&mut amira, &saved).await;
    ask_for_a_link(&server).await;
    saved.next().await;
    let offered = amira.open(SETTINGS).await;

    let set = environment.settings();
    let server = server.stop().await.with_smtp(set).start().await;
    let mut amira = amira.on(&server);
    ask_for_a_link(&server).await;
    environment.next().await;
    assert!(saved.is_empty());
    let page = about_email(&mut amira).await;
    page.shows("Set by your server’s operator");
    assert!(!page.offers(SAVE) && !page.offers("Turn off email"));
    // A page from before the start changes nothing either.
    amira
        .submit(&offered, SAVE, &[("host", "other.example.com")])
        .await;
    amira.submit(&offered, "Turn off email", &[]).await;

    let server = server.stop().await.with_smtp(Vec::new()).start().await;
    ask_for_a_link(&server).await;
    saved.next().await;
    assert!(environment.is_empty());
}

#[tokio::test]
async fn after_a_start_with_another_key_or_none_everything_but_email_works() {
    let server = start().await;
    let (mut amira, _) = set_up(&server).await;
    let project = create_project(&mut amira, "Checkout").await;
    save(&mut amira, &TYPED).await;
    let mut server = server;
    let others = [(Some(key("o")), "Card declined"), (None, "Out of stock")];
    for (number, (other, title)) in others.into_iter().enumerate() {
        server = server.stop().await.with_key(other.as_deref()).start().await;
        let mut amira = amira.on(&server);
        let page = about_email(&mut amira).await;
        page.shows_mark("Off");
        page.shows("encrypted with another Installation key");
        assert_eq!(page.offers(SAVE), other.is_some());
        amira
            .open("/")
            .await
            .shows("Email is off until the mail server’s password is entered again");
        // The host alone is not enough to use what cannot be opened.
        if other.is_some() {
            let refused = save(&mut amira, &[]).await;
            assert!(refused.is_wrong("password"));
        }
        assert_eq!(amira.open("/up").await.status, 200);
        let output = crate::support::process::command(server.data_dir(), &["status"], &[]).await;
        assert!(output.status.success(), "{output:?}");
        Sdk::new(&project)
            .on(&server)
            .capture(
                &event_id(number + 1),
                &serde_json::json!({ "message": title }),
            )
            .await;
        open_until_it_shows(&mut amira, "/projects/1/issues", title).await;
    }
    let server = server.stop().await.with_key(Some(&key("k"))).start().await;
    let mut amira = amira.on(&server);
    about_email(&mut amira).await.shows_mark("On");
    assert_eq!(save(&mut amira, &[]).await.status, 200);
}

#[tokio::test]
async fn a_test_email_signs_in_with_the_saved_password_which_no_answer_brings_to_the_page() {
    let directory = tempfile::tempdir().unwrap();
    // The fake one takes no email from anyone who does not sign in.
    let mut server = MailServer::start_with(Encryption::StartTls);
    let trusted = directory.path().join("trusted.pem");
    fs::write(&trusted, &server.certificate).unwrap();
    let key = key("k");
    let settings = [
        ("SECRET_KEY_BASE", &key[..]),
        ("SSL_CERT_FILE", trusted.to_str().unwrap()),
    ];
    let warder = WARDER.start_with(&directory.path().join("data"), &settings);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut amira, _) = set_up_in(browser, "").await;
    let port = server.address().port().to_string();
    let typed = [
        ("host", "127.0.0.1"),
        ("port", &port),
        ("security", "starttls"),
        ("username", mail::USERNAME),
        ("password", mail::PASSWORD),
        ("from", "warder@example.com"),
    ];
    let saved = save(&mut amira, &typed).await;
    let sent = amira.submit(&saved, "Send a test email", &[]).await;
    sent.shows("amira@example.com");
    assert_eq!(server.next().await.recipient, "amira@example.com");

    let echo = format!("AUTH PLAIN {SIGNS_IN} {}", mail::PASSWORD);
    for (command, reply, expected) in [
        (
            "AUTH",
            format!("535 5.7.8 {echo}"),
            "the sign-in: 535 5.7.8",
        ),
        (
            "AUTH",
            format!("535-{echo}\r\n535 {echo}"),
            "the sign-in: 535.",
        ),
        ("AUTH", echo.clone(), "the sign-in"),
        (
            "RCPT",
            format!("550 5.1.1 {echo}"),
            "the recipient: 550 5.1.1",
        ),
        (".", format!("451 {echo}"), "the email: 451."),
    ] {
        server.recover();
        server.reply(command, &reply);
        let failed = amira.submit(&saved, "Send a test email", &[]).await;
        failed.shows(expected);
        let holds = |text: &str| failed.html.contains(text);
        assert!(!holds(mail::PASSWORD) && !holds(SIGNS_IN), "{failed}");
    }
    keeps_the_password(&warder.stop());
}
