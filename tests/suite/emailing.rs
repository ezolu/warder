//! Emails that an Extension sends through [`Change::send_email`]: each is kept in the transaction of the Extension's own
//! change, sent once, also over a restart or a crash, and waits behind the core's own.

use std::time::Duration;

use rusqlite::Connection;

use warder::{
    extension::{Change, Email, Of},
    storage::Error,
};

use crate::support::{
    browser::Browser,
    extension::TestExtension,
    mail::MailServer,
    people::{PASSWORD, set_up},
    sdk::create_project,
    server::TestServer,
    soon,
};

const SECOND: Duration = Duration::from_secs(1);

fn email(to: &str, subject: &str) -> Email {
    Email {
        to: to.to_owned(),
        subject: subject.to_owned(),
        text: "Your plan renews tomorrow.\n".to_owned(),
    }
}

/// Keeps a note in the Extension's own table, and whatever else `also` does, in one transaction.
async fn note(
    extension: &TestExtension,
    note: &'static str,
    also: impl FnOnce(&Change<'_>) -> Result<(), Error> + Send + 'static,
) -> Result<(), Error> {
    let keep = move |change: &Change<'_>| {
        let sql = "INSERT INTO test_notes (project_id, note) VALUES (1, ?1)";
        change.execute(sql, [note])?;
        also(change)
    };
    extension.core().write(keep).await
}

#[tokio::test]
async fn an_email_is_sent_only_if_its_transaction_commits_and_once_over_a_restart() {
    let mut mail = MailServer::start();
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;

    let failed = note(&extension, "first", |change| {
        assert!(change.send_email(Of::User, email("lost@example.com", "Not sent"))?);
        change.execute("INSERT INTO test_notes (project_id) VALUES (1)", [])?;
        Ok(())
    });
    assert!(failed.await.unwrap_err().to_string().contains("NOT NULL"));
    let kept = note(&extension, "second", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Renewal"))?);
        Ok(())
    });
    kept.await.unwrap();

    let sent = mail.next().await;
    assert_eq!(
        (sent.recipient.as_str(), sent.subject.as_str()),
        ("ada@example.com", "Renewal")
    );
    assert_eq!(sent.text.trim(), "Your plan renews tomorrow.");

    // After a restart, the next email is the next one, and not the first again.
    let server = server.stop().await.start().await;
    let next = note(&extension, "third", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Receipt"))?);
        Ok(())
    });
    next.await.unwrap();
    assert_eq!(mail.next().await.subject, "Receipt");
    drop(server);
    assert!(mail.is_empty());
}

#[tokio::test]
async fn an_email_that_the_mail_server_did_not_take_is_tried_again_also_after_a_crash() {
    let mut mail = MailServer::start();
    mail.reply("RCPT", "451 4.3.0 Try again later");
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let started = server.clock.now();

    let kept = note(&extension, "renewal", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Renewal"))?);
        Ok(())
    });
    kept.await.unwrap();
    // It waits a minute before it is tried again.
    soon(server.clock.until_sleeping_until(started + 60 * SECOND)).await;
    assert_eq!(mail.told_recipient("ada@example.com"), 1);

    let stopped = server.crash().await;
    mail.recover();
    let server = stopped.start().await;
    soon(server.clock.until_sleeping_until(started + 60 * SECOND)).await;
    assert!(mail.is_empty());
    server.clock.advance(60 * SECOND);
    assert_eq!(mail.next().await.subject, "Renewal");

    let next = note(&extension, "receipt", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Receipt"))?);
        Ok(())
    });
    next.await.unwrap();
    assert_eq!(mail.next().await.subject, "Receipt");
    assert_eq!(mail.told_recipient("ada@example.com"), 3);
}

#[tokio::test]
async fn one_that_the_mail_server_never_takes_waits_twice_as_long_each_time_up_to_an_hour_and_is_dropped_after_30_tries()
 {
    let mut mail = MailServer::start();
    mail.reply("RCPT", "451 4.3.0 Try again later");
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;

    let kept = note(&extension, "renewal", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Renewal"))?);
        Ok(())
    });
    kept.await.unwrap();
    // It waits twice as long after each failure, from a minute up to an hour.
    let hour = 60 * 60;
    let mut waits = vec![60, 120, 240, 480, 960, 1920];
    waits.resize(29, hour);
    for (tries, wait) in (1..).zip(waits.into_iter().map(Some).chain([None])) {
        // After each failure, the whole lane waits a minute.
        let tried = server.clock.now();
        soon(server.clock.until_sleeping_until(tried + 60 * SECOND)).await;
        assert_eq!(mail.told_recipient("ada@example.com"), tries);
        let Some(wait) = wait else {
            break;
        };
        server.clock.advance(60 * SECOND);
        if wait > 60 {
            // Then the email until its next try.
            let next = tried + Duration::from_secs(wait);
            soon(server.clock.until_sleeping_until(next)).await;
            assert_eq!(mail.told_recipient("ada@example.com"), tries);
            server.clock.advance(Duration::from_secs(wait - 60));
        }
    }

    // After the 30th, it is dropped, and the next goes once the minute has passed.
    mail.recover();
    let next = note(&extension, "receipt", |change| {
        assert!(change.send_email(Of::User, email("bo@example.com", "Receipt"))?);
        Ok(())
    });
    next.await.unwrap();
    server.clock.advance(60 * SECOND);
    assert_eq!(mail.next().await.subject, "Receipt");
    // Once the mail server's answer is in, and its 10 seconds are no longer counted.
    let sending = server.clock.now() + 10 * SECOND;
    soon(async {
        while server.clock.deadlines().contains(&sending) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    server.clock.advance(2 * 60 * 60 * SECOND);
    let last = note(&extension, "last", |change| {
        assert!(change.send_email(Of::User, email("bo@example.com", "Last"))?);
        Ok(())
    });
    last.await.unwrap();
    assert_eq!(mail.next().await.subject, "Last");
    assert_eq!(mail.told_recipient("ada@example.com"), 30);
}

#[tokio::test]
async fn one_that_was_sent_is_not_sent_again_while_it_cannot_be_deleted() {
    let mut mail = MailServer::start();
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let started = server.clock.now();

    // The disk refuses to delete it once it was sent, as a full one or one with a fault would.
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE DELETE ON emails_due
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    let kept = note(&extension, "receipt", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Receipt"))?);
        Ok(())
    });
    kept.await.unwrap();
    assert_eq!(mail.next().await.subject, "Receipt");

    // The lane waits a minute before it tries to delete it again, and sends nothing meanwhile.
    soon(server.clock.until_sleeping_until(started + 60 * SECOND)).await;
    server.clock.advance(60 * SECOND);
    soon(server.clock.until_sleeping_until(started + 120 * SECOND)).await;
    assert!(mail.is_empty());

    // Once it is deleted, the next goes, and the first never again.
    main.execute_batch("DROP TRIGGER refuse").unwrap();
    server.clock.advance(60 * SECOND);
    let next = note(&extension, "next", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Next"))?);
        Ok(())
    });
    next.await.unwrap();
    assert_eq!(mail.next().await.subject, "Next");
    drop(server);
    assert!(mail.is_empty());
    assert_eq!(mail.told_recipient("ada@example.com"), 2);
}

#[tokio::test]
async fn one_whose_recipient_the_mail_server_refuses_for_good_is_dropped_and_holds_up_no_other() {
    let mut mail = MailServer::start();
    mail.reply_to("gone@example.com", Some("550 5.1.1 No such user"));
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let started = server.clock.now();

    let kept = note(&extension, "two", |change| {
        assert!(change.send_email(Of::User, email("gone@example.com", "Refused"))?);
        assert!(change.send_email(Of::User, email("ada@example.com", "Next"))?);
        Ok(())
    });
    kept.await.unwrap();
    // The next goes at once: the mail server is well, and only that recipient is refused.
    assert_eq!(mail.next().await.subject, "Next");

    // And the refused one is never tried again.
    // Once the mail server's answer to the last is in, and its 10 seconds are no longer counted.
    let sending = started + 10 * SECOND;
    soon(async {
        while server.clock.deadlines().contains(&sending) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    server.clock.advance(2 * 60 * 60 * SECOND);
    let later = note(&extension, "later", |change| {
        assert!(change.send_email(Of::User, email("ada@example.com", "Later"))?);
        Ok(())
    });
    later.await.unwrap();
    assert_eq!(mail.next().await.subject, "Later");
    assert_eq!(mail.told_recipient("gone@example.com"), 1);
    drop(server);
    assert!(mail.is_empty());
}

/// Asks for a link to set a new password for the Owner, Amira, which is one of the core's own emails.
async fn ask_for_a_link(server: &TestServer) {
    let mut browser = Browser::new(server);
    let page = browser.open("/password").await;
    let fields = [("email", "amira@example.com")];
    let page = browser.submit(&page, "Email me a link", &fields).await;
    page.shows("Check your email");
}

#[tokio::test]
async fn many_emails_wait_behind_the_cores_own_and_none_is_dropped() {
    const MANY: usize = 150;
    let mut mail = MailServer::start();
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    set_up(&server).await;
    let started = server.clock.now();

    // A link of the core's hangs as it is handed over, and meanwhile many more than wait in memory become due.
    mail.hang(".");
    ask_for_a_link(&server).await;
    soon(server.clock.until_sleeping_until(started + 10 * SECOND)).await;
    mail.until_hanging().await;
    let kept = note(&extension, "announcement", |change| {
        for owner in 0..MANY {
            let to = format!("owner-{owner}@example.com");
            assert!(change.send_email(Of::User, email(&to, &format!("News {owner}")))?);
        }
        Ok(())
    });
    kept.await.unwrap();
    ask_for_a_link(&server).await;
    mail.recover();

    // Once the first has had its 10 seconds, the second link goes before them, and then all of them in order.
    server.clock.advance(10 * SECOND);
    assert_eq!(mail.next().await.recipient, "amira@example.com");
    for owner in 0..MANY {
        assert_eq!(mail.next().await.subject, format!("News {owner}"));
    }
    ask_for_a_link(&server).await;
    assert_eq!(mail.next().await.recipient, "amira@example.com");
    assert!(mail.is_empty());
}

#[tokio::test]
async fn one_of_an_organisation_that_is_closed_at_its_turn_is_dropped() {
    let mut mail = MailServer::start();
    let extension = TestExtension::new();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    set_up(&server).await;
    let core = extension.core();

    assert!(core.close_organisation(1).await.unwrap());
    let kept = note(&extension, "closed", |change| {
        assert!(change.send_email(Of::Organisation(1), email("ada@example.com", "Dropped"))?);
        assert!(change.send_email(Of::User, email("ada@example.com", "Sent"))?);
        Ok(())
    });
    kept.await.unwrap();
    assert_eq!(mail.next().await.subject, "Sent");

    assert!(core.open_organisation(1).await.unwrap());
    let kept = note(&extension, "open", |change| {
        assert!(change.send_email(Of::Organisation(1), email("ada@example.com", "Open"))?);
        Ok(())
    });
    kept.await.unwrap();
    assert_eq!(mail.next().await.subject, "Open");
    drop(server);
    assert!(mail.is_empty());
}

#[tokio::test]
async fn one_kept_as_a_project_is_purged_is_sent() {
    let mut mail = MailServer::start();
    let extension = TestExtension::emailing_when_purged("ada@example.com");
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    create_project(&mut browser, "Shop").await;

    let settings = browser.open("/projects/1/settings").await;
    let typed = [("name", "Shop"), ("password", PASSWORD)];
    browser.submit(&settings, "Delete Project", &typed).await;
    let pending = browser.open("/projects?show=pending").await;
    browser.submit(&pending, "Delete permanently", &typed).await;

    // The Owners are told of the deletion first.
    assert_eq!(mail.next().await.recipient, "amira@example.com");
    assert_eq!(mail.next().await.subject, "Project 1 is purged");
}

#[tokio::test]
async fn without_a_mail_server_nothing_is_kept() {
    let extension = TestExtension::new();
    let _server = TestServer::start_with_extension(extension.clone()).await;
    let kept = note(&extension, "no mail", |change| {
        assert!(!change.send_email(Of::User, email("ada@example.com", "Nowhere"))?);
        Ok(())
    });
    kept.await.unwrap();
}
