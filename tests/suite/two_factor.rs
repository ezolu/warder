//! 2FA: setting it up, signing in with it, and what else asks for a code.

use std::{collections::BTreeSet, time::Duration};

use crate::support::{
    authenticator::{Authenticator, STEP, recovery_codes, set_up_2fa},
    browser::{Browser, Page},
    mail::MailServer,
    people::{PASSWORD, accept, invite, join, manage, row_of, set_up, shown_link, sign_in},
    process::recovery_link,
    sdk::create_project,
    server::TestServer,
    soon,
};

const AMIRA: &str = "amira@example.com";
const COLIN: &str = "colin@example.com";
const NEW_PASSWORD: &str = "a new battery staple";
const MINUTE: Duration = Duration::from_secs(60);

#[track_caller]
fn refuses(page: &Page, why: &str) {
    assert_eq!(page.status, 422, "{}", page.html);
    assert!(page.html.contains(why), "no {why:?} in {}", page.html);
}

/// Types `code` on `page`, which asks for it after the password, and returns what `browser` shows then.
async fn enter(browser: &mut Browser, page: &Page, code: &str) -> Page {
    browser.submit(page, "Sign in", &[("code", code)]).await
}

#[tokio::test]
async fn a_user_sets_up_2fa_and_signs_in_with_a_code_from_their_app() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let account = amira.open("/account").await;
    let section = account.section("Two-factor sign-in").unwrap();
    assert!(section.contains("Off Anyone with your password can sign in."));
    let page = amira.open(&account.link("Set up 2FA").unwrap()).await;

    let app = Authenticator::scan(&page);
    assert_eq!(
        app.scanned.as_str().split("secret=").next().unwrap(),
        "otpauth://totp/Warder:amira%40example.com?"
    );
    let asked: BTreeSet<_> = app.scanned.query_pairs().map(|it| it.0).collect();
    assert_eq!(asked, BTreeSet::from(["issuer".into(), "secret".into()]));
    // The same key, to type by hand.
    let by_hand = page.code()[0].replace(' ', "");
    assert!(app.scanned.as_str().contains(&format!("secret={by_hand}&")));

    let wrong = app.wrong_code(&server);
    let refused = amira
        .submit(
            &page,
            "Turn on 2FA",
            &[("password", PASSWORD), ("code", &wrong)],
        )
        .await;
    refuses(&refused, "This code is wrong.");
    // The app needs no other key.
    assert_eq!(Authenticator::scan(&refused).scanned, app.scanned);
    assert!(amira.open("/account").await.link("Set up 2FA").is_some());

    let code = app.code(&server);
    // As most apps show it.
    let spaced = format!("{} {}", &code[..3], &code[3..]);
    let done = amira
        .submit(
            &refused,
            "Turn on 2FA",
            &[("password", PASSWORD), ("code", &spaced)],
        )
        .await;

    let codes = recovery_codes(&done);
    assert_eq!(codes.iter().collect::<BTreeSet<_>>().len(), 10);
    let account = amira.open(&done.link("I have saved them").unwrap()).await;
    let section = account.section("Two-factor sign-in").unwrap();
    let on = "On since 1 Jan 2030, 00:00 UTC. 10 of 10 recovery codes left.";
    assert!(section.contains(on), "{section}");
    for code in &codes {
        assert!(!account.html.contains(code));
    }

    let (mut browser, challenge) = sign_in(&server, AMIRA).await;
    challenge.shows("<h1>Enter your 2FA code</h1>");
    // The password alone opens nothing.
    assert!(
        browser
            .open("/projects")
            .await
            .address
            .starts_with("/sign-in")
    );
    // The one that turned it on was used with that.
    refuses(
        &enter(&mut browser, &challenge, &code).await,
        "This code was used already.",
    );
    let wrong = app.wrong_code(&server);
    for wrong in ["", "12345", "what?", &wrong] {
        refuses(
            &enter(&mut browser, &challenge, wrong).await,
            "This code is wrong.",
        );
    }
    let code = app.next_code(&server);
    enter(&mut browser, &challenge, &code)
        .await
        .shows("<h1>Dashboard</h1>");
    assert_eq!(browser.open("/projects").await.address, "/projects");
}

/// Someone who finds a browser signed in cannot turn 2FA on with their own app and shut its User out.
#[tokio::test]
async fn turning_on_2fa_asks_for_the_password() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let page = amira.open("/account/2fa").await;
    let app = Authenticator::scan(&page);
    let code = app.code(&server);
    for wrong in ["", "not her password at all"] {
        let typed = [("password", wrong), ("code", &*code)];
        let refused = amira.submit(&page, "Turn on 2FA", &typed).await;
        refuses(&refused, "This password is wrong.");
        assert_eq!(Authenticator::scan(&refused).scanned, app.scanned);
    }
    assert!(amira.open("/account").await.link("Set up 2FA").is_some());

    let typed = [("password", PASSWORD), ("code", &*code)];
    recovery_codes(&amira.submit(&page, "Turn on 2FA", &typed).await);
    assert!(amira.open("/account").await.link("Set up 2FA").is_none());
}

/// The examples of RFC 6238, of which an app shows the last six digits.
#[tokio::test]
async fn codes_are_those_of_the_standard() {
    for (seconds, code) in [
        (59, "287082"),
        (1_111_111_109, "081804"),
        (1_111_111_111, "050471"),
        (1_234_567_890, "005924"),
        (2_000_000_000, "279037"),
        (20_000_000_000_i64, "353130"),
    ] {
        let server = TestServer::start_when(seconds as f64).await;
        let (mut amira, _) = set_up(&server).await;
        let page = amira.open("/account/2fa").await;
        // The key of the examples, as an app would have it.
        let key = data_encoding::BASE32_NOPAD.encode(b"12345678901234567890");
        let typed = [("key", &key[..]), ("password", PASSWORD), ("code", code)];
        recovery_codes(&amira.submit(&page, "Turn on 2FA", &typed).await);
    }
}

/// Enters Amira's password in one browser for each of `codes`, sends those at the same moment, and returns what they show.
async fn enter_at_once(server: &TestServer, codes: &[String]) -> Vec<Page> {
    let mut entering = Vec::new();
    for code in codes {
        let (browser, page) = sign_in(server, AMIRA).await;
        entering.push((browser, page, code.clone()));
    }
    let entering = entering.into_iter().map(|(mut browser, page, code)| {
        tokio::spawn(async move { enter(&mut browser, &page, &code).await })
    });
    let mut pages = Vec::new();
    // Started together, and only then awaited.
    for entering in entering.collect::<Vec<_>>() {
        pages.push(soon(entering).await.unwrap());
    }
    pages
}

#[tokio::test]
async fn a_code_works_once_also_when_two_come_at_once() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let (app, recovery) = set_up_2fa(&mut amira, &server).await;
    for code in [app.next_code(&server), recovery[0].clone()] {
        let pages = enter_at_once(&server, &vec![code; 4]).await;
        let let_in = pages.iter().filter(|page| page.status == 200);
        assert_eq!(let_in.count(), 1);
        let refused = pages.iter().filter(|page| page.status == 422);
        assert_eq!(refused.count(), 3);
    }

    // Nor does it work after a restart, or while the app of someone else would still show it.
    let code = app.next_code(&server);
    let (mut browser, page) = sign_in(&server, AMIRA).await;
    enter(&mut browser, &page, &code)
        .await
        .shows("<h1>Dashboard</h1>");
    let server = server.stop().await.start().await;
    server.clock.advance(STEP);
    let (mut browser, page) = sign_in(&server, AMIRA).await;
    refuses(
        &enter(&mut browser, &page, &code).await,
        "This code was used already.",
    );
    // Nor one from before it.
    let before = app.code_at(server.clock.now().as_second() - 60);
    refuses(
        &enter(&mut browser, &page, &before).await,
        "This code is wrong.",
    );
}

#[tokio::test]
async fn a_code_is_taken_one_step_early_or_late_and_no_more() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let (app, _) = set_up_2fa(&mut amira, &server).await;
    for (steps, is_taken) in [(-2, false), (-1, true), (2, false), (1, true)] {
        server.clock.advance(5 * MINUTE);
        let (mut browser, page) = sign_in(&server, AMIRA).await;
        let code = app.code_at(server.clock.now().as_second() + steps * 30);
        let entered = enter(&mut browser, &page, &code).await;
        assert_eq!(entered.status == 200, is_taken, "{steps}");
    }
}

#[tokio::test]
async fn a_recovery_code_signs_in_once_without_the_app() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let (_, codes) = set_up_2fa(&mut amira, &server).await;

    let (mut browser, page) = sign_in(&server, AMIRA).await;
    let page = browser
        .open(&page.link("Use a recovery code").unwrap())
        .await;
    page.shows("<h1>Use a recovery code</h1>");
    page.shows("warder recover");
    for wrong in ["", "aaaaa-aaaaa", "aaaaa"] {
        let refused = enter(&mut browser, &page, wrong).await;
        refuses(&refused, "This code is wrong.");
        assert!(refused.html.contains("<h1>Use a recovery code</h1>"));
    }
    // As someone types it from paper.
    let typed = format!(" {} ", codes[3].to_uppercase().replace('-', " "));
    enter(&mut browser, &page, &typed)
        .await
        .shows("<h1>Dashboard</h1>");

    let account = browser.open("/account").await;
    account.shows("9 of 10 recovery codes left.");
    let (mut browser, page) = sign_in(&server, AMIRA).await;
    refuses(
        &enter(&mut browser, &page, &codes[3]).await,
        "This code is wrong.",
    );
    enter(&mut browser, &page, &codes[4])
        .await
        .shows("<h1>Dashboard</h1>");
}

#[tokio::test]
async fn guessing_is_limited_but_shuts_nobody_out() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "viewer").await;
    let (app, recovery) = set_up_2fa(&mut amira, &server).await;
    let (colins, _) = set_up_2fa(&mut colin, &server).await;
    server.clock.advance(MINUTE);

    // Someone knows the password, and tries many codes at the same moment.
    let guesses = vec![app.wrong_code(&server); 12];
    let pages = enter_at_once(&server, &guesses).await;
    let says = |why: &str| pages.iter().filter(|it| it.html.contains(why)).count();
    assert_eq!(
        (says("This code is wrong."), says("too many wrong codes")),
        (5, 7)
    );

    let (mut browser, page) = sign_in(&server, AMIRA).await;
    let code = app.code(&server);
    refuses(
        &enter(&mut browser, &page, &code).await,
        "too many wrong codes",
    );
    // Nobody else waits, and a recovery code still works.
    let (mut other, page) = sign_in(&server, COLIN).await;
    let code = colins.code(&server);
    enter(&mut other, &page, &code)
        .await
        .shows("<h1>Dashboard</h1>");
    let (mut other, page) = sign_in(&server, AMIRA).await;
    enter(&mut other, &page, &recovery[0])
        .await
        .shows("<h1>Dashboard</h1>");

    // After a minute there is one more try, then after two, and so on up to an hour.
    for minutes in [1, 2, 4, 8, 16, 32, 60, 60] {
        server
            .clock
            .advance(minutes * MINUTE - Duration::from_secs(1));
        let (mut browser, page) = sign_in(&server, AMIRA).await;
        let code = app.code(&server);
        refuses(
            &enter(&mut browser, &page, &code).await,
            "too many wrong codes",
        );
        server.clock.advance(Duration::from_secs(1));
        let wrong = app.wrong_code(&server);
        refuses(
            &enter(&mut browser, &page, &wrong).await,
            "This code is wrong.",
        );
    }
    server.clock.advance(60 * MINUTE);
    // A right one ends it.
    for _ in 0..2 {
        let (mut browser, page) = sign_in(&server, AMIRA).await;
        let wrong = app.wrong_code(&server);
        let code = app.next_code(&server);
        enter(&mut browser, &page, &code)
            .await
            .shows("<h1>Dashboard</h1>");
        for _ in 0..4 {
            let (mut browser, page) = sign_in(&server, AMIRA).await;
            refuses(
                &enter(&mut browser, &page, &wrong).await,
                "This code is wrong.",
            );
        }
    }
}

#[tokio::test]
async fn the_code_has_to_follow_the_password_soon_and_leads_to_where_they_wanted() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let (app, recovery) = set_up_2fa(&mut amira, &server).await;

    let mut browser = Browser::new(&server);
    // Without the password there is nothing to enter a code for.
    assert_eq!(browser.open("/sign-in/code").await.address, "/sign-in");
    let page = browser.open("/projects?a=b").await;
    let fields = [("email", AMIRA), ("password", PASSWORD)];
    let page = browser.submit(&page, "Sign in", &fields).await;
    assert_eq!(page.address, "/sign-in/code?next=%2Fprojects%3Fa%3Db");
    let late = page;

    server.clock.advance(10 * MINUTE);
    let again = enter(&mut browser, &late, &recovery[0]).await;
    again.shows("Start again with your password.");
    let page = browser.submit(&again, "Sign in", &fields).await;
    let page = browser
        .open(&page.link("Use a recovery code").unwrap())
        .await;
    let page = browser
        .open(&page.link("Use the app instead").unwrap())
        .await;
    server.clock.advance(9 * MINUTE);
    let code = app.code(&server);
    let opened = enter(&mut browser, &page, &code).await;
    assert_eq!(opened.address, "/projects?a=b");
    // Whoever is signed in is not asked.
    assert_eq!(browser.open("/sign-in/code").await.address, "/");
}

#[tokio::test]
async fn setting_it_up_ends_every_session_that_was_started_without_a_code() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let (mut thief, _) = sign_in(&server, AMIRA).await;
    let page = thief.open("/account/2fa").await;
    set_up_2fa(&mut amira, &server).await;
    assert_eq!(thief.open("/").await.address, "/sign-in");
    assert_eq!(amira.open("/").await.address, "/");

    // It is not replaced by setting it up again, which would have to ask for a code of the app in use, even with the
    // password.
    assert_eq!(amira.open("/account/2fa").await.address, "/account");
    let app = Authenticator::scan(&page);
    let key = app.scanned.query_pairs().next().unwrap().1.into_owned();
    let own = amira.open("/account").await;
    let token = own.field("form_token").attributes["value"].clone();
    let code = app.code(&server);
    let fields = [
        ("form_token", &*token),
        ("key", &key),
        ("password", PASSWORD),
        ("code", &code),
    ];
    let refused = amira.post_all("/account/2fa", &fields).await;
    assert_eq!(refused.address, "/account");
    let (mut browser, page) = sign_in(&server, AMIRA).await;
    let code = app.next_code(&server);
    refuses(
        &enter(&mut browser, &page, &code).await,
        "This code is wrong.",
    );
}

#[tokio::test]
async fn a_password_reset_does_not_go_around_2fa() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let (app, _) = set_up_2fa(&mut amira, &server).await;
    let (mut half, half_page) = sign_in(&server, AMIRA).await;

    let mut browser = Browser::new(&server);
    let forgot = browser.open("/password").await;
    let fields = [("email", AMIRA)];
    browser.submit(&forgot, "Email me a link", &fields).await;
    let link = mail.next().await.link();
    let page = browser
        .open(link.strip_prefix(server.origin()).unwrap())
        .await;
    let fields = [("password", NEW_PASSWORD)];
    let reset = browser.submit(&page, "Set password", &fields).await;
    assert_eq!(reset.address, "/sign-in?after=reset");

    let fields = [("email", AMIRA), ("password", NEW_PASSWORD)];
    let page = browser.submit(&reset, "Sign in", &fields).await;
    page.shows("<h1>Enter your 2FA code</h1>");
    assert!(browser.open("/").await.address.starts_with("/sign-in"));
    // Whoever knew the old password can neither go on with it nor use up the guesses.
    let wrong = app.wrong_code(&server);
    for _ in 0..6 {
        let again = enter(&mut half, &half_page, &wrong).await;
        again.shows("Start again with your password.");
    }
    let code = app.next_code(&server);
    enter(&mut browser, &page, &code)
        .await
        .shows("<h1>Dashboard</h1>");
}

/// Presses `button` on the Account of whoever uses `browser`, and returns what it shows then.
async fn confirm(browser: &mut Browser, button: &str, typed: &[(&str, &str)]) -> Page {
    let account = browser.open("/account").await;
    browser.submit(&account, button, typed).await
}

#[tokio::test]
async fn whatever_asks_for_the_password_also_asks_for_a_code() {
    let mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let account = amira.open("/account").await;
    assert!(!account.html.contains("name=\"code\""));
    let (app, _) = set_up_2fa(&mut amira, &server).await;

    let new = [
        ("email", "noor@example.com"),
        ("new_password", NEW_PASSWORD),
    ];
    for (button, password, typed, done) in [
        ("Email me a link", "password", &new[..1], "noor@example.com"),
        (
            "Change password",
            "current_password",
            &new[1..],
            "Your password was changed.",
        ),
        (
            "Make new codes",
            "password",
            &[],
            "<h1>Save your recovery codes</h1>",
        ),
        ("Turn off 2FA", "password", &[], "2FA is off."),
    ] {
        let own = if button.contains("codes") || button.contains("off") {
            NEW_PASSWORD
        } else {
            PASSWORD
        };
        let code = app.next_code(&server);
        let wrong = app.wrong_code(&server);
        let typed = |password_typed, code| {
            let proof = [(password, password_typed), ("code", code)];
            typed.iter().copied().chain(proof).collect::<Vec<_>>()
        };
        let refused = confirm(&mut amira, button, &typed("not my password", &code)).await;
        refuses(&refused, "This password is wrong.");
        for none in ["", &wrong] {
            let refused = confirm(&mut amira, button, &typed(own, none)).await;
            refuses(&refused, "This code is wrong.");
            assert!(!refused.html.contains("This password is wrong."));
        }
        // The one that came with the wrong password was not used up.
        let confirmed = confirm(&mut amira, button, &typed(own, &code)).await;
        confirmed.shows(done);
    }
    // Off, with nothing left of it.
    let account = amira.open("/account").await;
    assert!(account.link("Set up 2FA").is_some());
    assert!(!account.html.contains("name=\"code\""));
    let typed = [
        ("current_password", NEW_PASSWORD),
        ("new_password", PASSWORD),
    ];
    confirm(&mut amira, "Change password", &typed)
        .await
        .shows("Your password was changed.");
    sign_in(&server, AMIRA).await.1.shows("<h1>Dashboard</h1>");
}

#[tokio::test]
async fn someone_leaves_with_a_code() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "viewer").await;
    let (_, recovery) = set_up_2fa(&mut colin, &server).await;
    let typed = [("password", PASSWORD)];
    let refused = confirm(&mut colin, "Leave Organisation", &typed).await;
    refuses(&refused, "This code is wrong.");
    // Someone may have lost their device.
    let typed = [("password", PASSWORD), ("code", &*recovery[0])];
    confirm(&mut colin, "Leave Organisation", &typed)
        .await
        .shows("You have left.");
    assert!(!amira.open("/members").await.html.contains(COLIN));
}

#[tokio::test]
async fn new_recovery_codes_replace_the_old_ones() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let (app, old) = set_up_2fa(&mut amira, &server).await;
    let typed = [("password", PASSWORD), ("code", &*old[0])];
    let made = confirm(&mut amira, "Make new codes", &typed).await;
    let new = recovery_codes(&made);
    assert_eq!(new.len(), 10);
    assert!(new.iter().all(|code| !old.contains(code)));
    let account = amira.open(&made.link("I have saved them").unwrap()).await;
    account.shows("10 of 10 recovery codes left.");

    let (mut browser, page) = sign_in(&server, AMIRA).await;
    refuses(
        &enter(&mut browser, &page, &old[1]).await,
        "This code is wrong.",
    );
    enter(&mut browser, &page, &new[1])
        .await
        .shows("<h1>Dashboard</h1>");
    // The app is the same.
    let (mut browser, page) = sign_in(&server, AMIRA).await;
    let code = app.next_code(&server);
    enter(&mut browser, &page, &code)
        .await
        .shows("<h1>Dashboard</h1>");
}

#[tokio::test]
async fn recovery_from_the_server_turns_2fa_off() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    set_up_2fa(&mut amira, &server).await;
    let link = recovery_link(server.data_dir(), AMIRA).await;
    let mut browser = Browser::new(&server);
    let page = browser
        .open(link.strip_prefix(server.origin()).unwrap())
        .await;
    page.shows("turns off your 2FA");
    // Nothing has changed yet.
    sign_in(&server, AMIRA)
        .await
        .1
        .shows("<h1>Enter your 2FA code</h1>");

    let fields = [("password", PASSWORD)];
    let dashboard = browser.submit(&page, "Set password", &fields).await;
    dashboard.shows("<h1>Dashboard</h1>");
    assert!(browser.open("/account").await.link("Set up 2FA").is_some());
    sign_in(&server, AMIRA).await.1.shows("<h1>Dashboard</h1>");
}

/// Has `owner` require 2FA of every Member, or stop that, and returns what their browser shows then.
async fn require(owner: &mut Browser, button: &str) -> Page {
    let settings = owner.open("/organisation/settings").await;
    owner.submit(&settings, button, &[]).await
}

#[tokio::test]
async fn an_owner_requires_2fa_and_who_has_none_is_sent_to_set_it_up() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "contributor").await;
    let settings = amira.open("/members").await.link("Settings").unwrap();
    let settings = amira.open(&settings).await;
    let section = settings.section("Two-factor sign-in").unwrap();
    assert!(
        section.contains("Optional None of 2 Members uses it."),
        "{section}"
    );
    assert!(
        section.contains("Amira Khan and Colin have no 2FA."),
        "{section}"
    );
    assert!(section.contains("You have none yourself"), "{section}");
    set_up_2fa(&mut amira, &server).await;
    let projects = colin.open("/projects").await;
    let account = colin.open("/account").await;

    let required = require(&mut amira, "Require 2FA").await;

    let section = required.section("Two-factor sign-in").unwrap();
    assert!(section.contains("Required for every Member."), "{section}");
    assert!(
        section.contains("1 Member still has to set it up: Colin."),
        "{section}"
    );
    // Also a form that was open does nothing any more.
    let typed = [("name", "Nobody")];
    let sent = colin.submit(&account, "Save name", &typed).await;
    assert_eq!(sent.address, "/account/2fa");
    let page = colin.open("/projects?a=b").await;
    assert_eq!(page.address, "/account/2fa?next=%2Fprojects%3Fa%3Db");
    page.shows("Acme &#38; Sons requires 2FA.");
    assert!(page.offers("Sign out"));
    assert!(page.link("Cancel").is_none());
    let nowhere = colin.open("/nothing").await;
    assert_eq!(nowhere.status, 404);
    assert_eq!(nowhere.link_in_rail("All Projects"), None);
    assert!(projects.link_in_rail("All Projects").is_some());

    let app = Authenticator::scan(&page);
    let wrong = app.wrong_code(&server);
    let refused = colin
        .submit(
            &page,
            "Turn on 2FA",
            &[("password", PASSWORD), ("code", &wrong)],
        )
        .await;
    refuses(&refused, "Acme &#38; Sons requires 2FA.");
    assert_eq!(
        colin.open("/projects").await.address,
        "/account/2fa?next=%2Fprojects"
    );
    let code = app.code(&server);
    let done = colin
        .submit(
            &refused,
            "Turn on 2FA",
            &[("password", PASSWORD), ("code", &code)],
        )
        .await;
    recovery_codes(&done);
    assert_eq!(done.link("I have saved them").unwrap(), "/projects?a=b");
    assert_eq!(colin.open("/projects?a=b").await.address, "/projects?a=b");
    colin.open("/").await.shows("Colin");
    let settings = amira.open("/organisation/settings").await;
    settings.shows("Everyone uses it.");

    // Whoever joins now has to start with that, and can sign out instead.
    let invited = invite(&mut amira, "dana@example.com", "viewer").await;
    let (mut dana, page) = accept(&server, &shown_link(&server, &invited), "Dana").await;
    assert_eq!(page.address, "/account/2fa");
    let signed_out = dana.submit(&page, "Sign out", &[]).await;
    assert_eq!(signed_out.address, "/sign-in");
    let (mut dana, page) = sign_in(&server, "dana@example.com").await;
    assert_eq!(page.address, "/account/2fa");
    let code = Authenticator::scan(&page).code(&server);
    let done = dana
        .submit(
            &page,
            "Turn on 2FA",
            &[("password", PASSWORD), ("code", &code)],
        )
        .await;
    assert_eq!(done.link("I have saved them").unwrap(), "/");

    // Turning it off is a way to another device, and not around it.
    server.clock.advance(STEP);
    let code = app.code(&server);
    let account = colin.open("/account").await;
    account.shows("Acme &#38; Sons requires 2FA, so you then have to set it up again");
    let typed = [("password", PASSWORD), ("code", &*code)];
    let off = colin.submit(&account, "Turn off 2FA", &typed).await;
    assert!(off.address.starts_with("/account/2fa"), "{}", off.address);

    require(&mut amira, "Stop requiring 2FA")
        .await
        .shows("Optional");
    assert_eq!(colin.open("/projects").await.address, "/projects");
}

/// Every address, so that one that is added later is covered.
#[tokio::test]
async fn until_they_have_set_it_up_they_can_do_nothing_else() {
    // For anyone, signed in or not.
    let for_anyone = [
        "/up",
        "/assets/{name}",
        "/api/{*address}",
        "/setup",
        "/sign-in",
        "/sign-in/code",
        "/password",
        "/password/{link}",
        "/invitations/{link}",
        "/emails/confirm/{link}",
        "/emails/stop/{link}",
        "/emails/allow/{link}",
        "/theme",
    ];
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut olga = join(&server, &mut amira, ("Olga", "olga@example.com"), "owner").await;
    set_up_2fa(&mut amira, &server).await;
    require(&mut amira, "Require 2FA").await;
    let page = olga.open("/account/2fa").await;
    let token = page.field("form_token").attributes["value"].clone();
    let mut tried = 0;
    for route in server.routes() {
        let (method, address) = route.split_once(' ').unwrap();
        if for_anyone.contains(&address) || ["/account/2fa", "/sign-out"].contains(&address) {
            continue;
        }
        let parts = address.split('/').map(|part| match part.starts_with('{') {
            true => "1",
            false => part,
        });
        let address = parts.collect::<Vec<_>>().join("/");
        let page = match method {
            "GET" => olga.open(&address).await,
            _ => olga.post_all(&address, &[("form_token", &token)]).await,
        };
        assert!(
            page.address.starts_with("/account/2fa"),
            "{route}: {}",
            page.address
        );
        page.shows("<h1>Set up 2FA</h1>");
        tried += 1;
    }
    assert!(tried > 40, "{tried}");
}

#[tokio::test]
async fn what_is_open_ends_when_2fa_becomes_required_or_is_turned_off() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "viewer").await;
    create_project(&mut amira, "Shop").await;
    set_up_2fa(&mut amira, &server).await;
    let stream = "/logs?view=stream";
    let page = amira.open(stream).await;
    let mut amiras = amira.watch(&page).await;
    let page = colin.open(stream).await;
    let mut live = colin.watch(&page).await;

    require(&mut amira, "Require 2FA").await;
    assert!(live.next().await.is_none());
    let again = colin.request_live(&page.live().unwrap()).await;
    assert_eq!(again.status(), 303);

    set_up_2fa(&mut colin, &server).await;
    let mut live = colin.watch(&page).await;
    manage(&mut amira, COLIN, "Turn off 2FA", &[]).await;
    assert!(live.next().await.is_none());
    // That of someone who has it goes on.
    server.clock.advance(Duration::from_secs(40));
    assert_eq!(amiras.next_event().await.unwrap(), ":");
}

#[tokio::test]
async fn who_may_turn_off_whose_2fa_and_see_who_uses_it() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut people = Vec::new();
    for role in ["owner", "admin", "contributor", "viewer"] {
        let email = format!("{role}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), role).await;
        set_up_2fa(&mut browser, &server).await;
        people.push((role, email, browser));
    }
    let emails: Vec<_> = people.iter().map(|(_, email, _)| email.clone()).collect();
    let mut ids = Vec::new();
    for email in &emails {
        ids.push(id_of(&mut amira, email).await);
    }

    for (by, (role, own, browser)) in people.iter_mut().enumerate() {
        let members = browser.open("/members").await;
        for (email, uses_it) in emails
            .iter()
            .map(|it| (&**it, true))
            .chain([(AMIRA, false)])
        {
            let row = row_of(&members, email);
            let sees = ["owner", "admin"].contains(role);
            assert_eq!(
                row.html.contains(">2FA on<"),
                sees && uses_it,
                "{role}: {email}"
            );
            assert_eq!(
                row.html.contains(">No 2FA<"),
                sees && !uses_it,
                "{role}: {email}"
            );
        }
        for (of, email) in emails.iter().enumerate() {
            let may = of != by && (by == 0 || by == 1 && of > 0);
            let row = row_of(&members, email);
            assert_eq!(row.offers("Turn off 2FA"), may, "{role}: {email}");
            if may {
                continue;
            }
            // Sent all the same, it does nothing.
            let token = members.field("form_token").attributes["value"].clone();
            let action = format!("/members/{}/2fa/off", ids[of]);
            let refused = browser.post_all(&action, &[("form_token", &token)]).await;
            if own == email && by < 2 {
                // Their own is on their Account, which asks for the password and a code.
                assert_eq!(refused.address, "/account");
            } else {
                assert_eq!(refused.status, 403, "{role}: {email}");
            }
            let (_, page) = sign_in(&server, email).await;
            page.shows("<h1>Enter your 2FA code</h1>");
        }
    }

    for (by, of) in [(1, 2), (1, 3), (0, 1)] {
        let done = manage(&mut people[by].2, &emails[of], "Turn off 2FA", &[]).await;
        done.shows("now signs in with only their password.");
        assert!(row_of(&done, &emails[of]).html.contains(">No 2FA<"));
        sign_in(&server, &emails[of])
            .await
            .1
            .shows("<h1>Dashboard</h1>");
        assert_eq!(people[of].2.open("/").await.address, "/");
    }
    let done = manage(&mut amira, &emails[0], "Turn off 2FA", &[]).await;
    done.shows("owner now signs in with only their password.");
}

/// The id of the Member with the address `email`.
async fn id_of(owner: &mut Browser, email: &str) -> String {
    let members = owner.open("/members").await;
    let (action, _) = row_of(&members, email).form("Remove Member");
    action.split('/').nth(2).unwrap().to_owned()
}
