//! What a User changes about themselves on their Account: the name, the password and the email address.

use std::time::Duration;

use crate::support::{
    browser::{Browser, Page},
    mail::MailServer,
    people::{PASSWORD, accept, invite, join, row_of, set_up, shown_link, sign_in},
    process::recovery_link,
    sdk::open_until_it_shows,
    server::TestServer,
    soon,
};

const AMIRA: &str = "amira@example.com";
const VERA: &str = "vera@example.com";
const NOOR: &str = "noor@example.com";
const HOUR: Duration = Duration::from_secs(60 * 60);
const NEW_PASSWORD: &str = "a new battery staple";

/// Presses `button` on the Account of whoever uses `browser`, and returns what it shows then.
async fn change(browser: &mut Browser, button: &str, typed: &[(&str, &str)]) -> Page {
    let account = browser.open("/account").await;
    browser.submit(&account, button, typed).await
}

#[track_caller]
fn refuses(page: &Page, status: u16, why: &str) {
    assert_eq!(page.status, status, "{}", page.html);
    assert!(page.html.contains(why), "no {why:?} in {}", page.html);
}

#[tokio::test]
async fn a_user_changes_their_name_wherever_it_is_shown() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut ada = join(&server, &mut amira, ("Ada", "ada@example.com"), "admin").await;
    let invited = invite(&mut ada, VERA, "viewer").await;
    let invitation = shown_link(&server, &invited);

    let changed = change(&mut ada, "Save name", &[("name", "  Ada <3 Noor ")]).await;

    changed.shows("Your name is now Ada &#60;3 Noor.");
    assert_eq!(changed.field("name").attributes["value"], "Ada <3 Noor");
    changed.shows("<span class=\"truncate\">Ada &#60;3 Noor</span>");
    let members = amira.open("/members").await;
    let row = row_of(&members, "ada@example.com");
    assert!(row.html.contains("<b>Ada &#60;3 Noor</b>"), "{}", row.html);
    members.shows("Invited by Ada &#60;3 Noor. ");
    let offer = Browser::new(&server).open(&invitation).await;
    offer.shows("Ada &#60;3 Noor invited you");

    for (typed, why) in [
        (" ", "Enter a name."),
        (&*"x".repeat(101), "Use at most 100 characters."),
        ("Ada\u{7}", "Use only ordinary characters."),
    ] {
        let refused = change(&mut ada, "Save name", &[("name", typed)]).await;
        refuses(&refused, 422, why);
        // Only the field has what was typed.
        assert!(
            refused
                .html
                .contains("<span class=\"truncate\">Ada &#60;3 Noor</span>")
        );
    }
    ada.open("/").await.shows("Ada &#60;3 Noor");
}

/// Asks for a link to reset the password of `email`, and returns its address.
async fn reset_link(server: &TestServer, mail: &mut MailServer, email: &str) -> String {
    let mut visitor = Browser::new(server);
    let forgot = visitor.open("/password").await;
    let fields = [("email", email)];
    visitor.submit(&forgot, "Email me a link", &fields).await;
    let email = mail.next().await;
    assert_eq!(email.subject, "Reset your Warder password");
    address(server, &email.link())
}

fn address(server: &TestServer, link: &str) -> String {
    link.strip_prefix(server.origin()).unwrap().to_owned()
}

/// Signs in with `password`, and returns what the browser shows then.
async fn sign_in_with(server: &TestServer, email: &str, password: &str) -> Page {
    let mut browser = Browser::new(server);
    let page = browser.open("/sign-in").await;
    let fields = [("email", email), ("password", password)];
    browser.submit(&page, "Sign in", &fields).await
}

#[tokio::test]
async fn a_user_changes_their_password_and_their_other_sessions_end() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let (mut on_phone, _) = sign_in(&server, AMIRA).await;
    let reset = reset_link(&server, &mut mail, AMIRA).await;
    let recovery = address(&server, &recovery_link(server.data_dir(), AMIRA).await);
    // Someone who has read the cookie.
    let mut thief = amira.clone();

    let too_long = "x".repeat(2000);
    for (current, new, why) in [
        ("", NEW_PASSWORD, "This password is wrong."),
        ("not my password", NEW_PASSWORD, "This password is wrong."),
        (&too_long, NEW_PASSWORD, "This password is wrong."),
        (PASSWORD, "too short", "Use at least 12 characters."),
        (PASSWORD, &too_long, "This password is too long."),
    ] {
        let typed = [("current_password", current), ("new_password", new)];
        let refused = change(&mut amira, "Change password", &typed).await;
        refuses(&refused, 422, why);
        for field in ["current_password", "new_password"] {
            assert_eq!(refused.field(field).attributes["value"], "");
        }
    }
    assert_eq!(on_phone.open("/").await.address, "/");

    let typed = [
        ("current_password", PASSWORD),
        ("new_password", NEW_PASSWORD),
    ];
    let changed = change(&mut amira, "Change password", &typed).await;

    changed.shows("Your password was changed.");
    assert_eq!(amira.open("/").await.address, "/");
    for browser in [&mut on_phone, &mut thief] {
        assert_eq!(browser.open("/").await.address, "/sign-in");
    }
    assert_eq!(sign_in_with(&server, AMIRA, PASSWORD).await.status, 422);
    sign_in_with(&server, AMIRA, NEW_PASSWORD)
        .await
        .shows("<h1>Dashboard</h1>");
    // Whoever has a link from before cannot set another one.
    for link in [reset, recovery] {
        let ended = Browser::new(&server).open(&link).await;
        refuses(&ended, 410, "This link does not work any more");
    }
}

/// Asks to move to the address `email`, and returns what the browser shows then.
async fn ask_to_move(browser: &mut Browser, email: &str) -> Page {
    let typed = [("email", email), ("password", PASSWORD)];
    change(browser, "Email me a link", &typed).await
}

#[tokio::test]
async fn a_user_moves_to_another_address_through_a_link_sent_there() {
    let mut mail = MailServer::start();
    let base_url = "https://example.com/tools/warder";
    let server = TestServer::start_with_mail_at(&mail, base_url).await;
    let (mut amira, _) = set_up(&server).await;
    let account = amira.open("/tools/warder/account").await;
    for (email, password, why) in [
        (NOOR, "", "This password is wrong."),
        (NOOR, "not my password", "This password is wrong."),
        ("noor", PASSWORD, "Enter an email address"),
        (
            " AMIRA@example.com",
            PASSWORD,
            "This is your address already.",
        ),
    ] {
        let typed = [("email", email), ("password", password)];
        let refused = amira.submit(&account, "Email me a link", &typed).await;
        refuses(&refused, 422, why);
        assert_eq!(refused.field("email").attributes["value"], email);
    }

    let typed = [("email", " Noor@Example.com "), ("password", PASSWORD)];
    let asked = amira.submit(&account, "Email me a link", &typed).await;

    let waits = "Open the link that was emailed to noor@example.com before 1 Jan 2030, 01:00 UTC.";
    assert!(asked.section("Email address").unwrap().contains(waits));
    let email = mail.next().await;
    assert_eq!((&*email.recipient, &*email.to), (NOOR, NOOR));
    assert_eq!(email.subject, "Confirm your new address for Warder");
    let who = "amira@example.com asked to sign in with noor@example.com instead, to Warder at \
        https://example.com/tools/warder/";
    assert!(email.text.contains(who), "{}", email.text);
    let link = email.link();
    assert!(link.starts_with("https://example.com/tools/warder/account/email/"));
    assert!(!asked.html.contains(link.rsplit_once('/').unwrap().1));
    // Opening it changes nothing, because programs that check links do that too.
    let confirm = amira.open(&address(&server, &link)).await;
    confirm.shows("Once you confirm, you sign in with <b>noor@example.com</b>");
    amira.open("/tools/warder/").await.shows(AMIRA);
    assert!(mail.is_empty());

    let moved = amira.submit(&confirm, "Use this address", &[]).await;

    moved.shows("Your address is now noor@example.com.");
    assert!(!moved.html.contains(AMIRA));
    assert!(!moved.html.contains("Open the link"));
    let told = mail.next().await;
    assert_eq!((&*told.recipient, &*told.to), (AMIRA, AMIRA));
    assert_eq!(told.subject, "Your address for Warder was changed");
    assert!(told.text.contains("noor@example.com"), "{}", told.text);
    // It works once.
    let again = amira.submit(&confirm, "Use this address", &[]).await;
    refuses(&again, 410, "This link does not work any more");
    for (email, status) in [(AMIRA, 422), (NOOR, 200)] {
        let mut browser = Browser::new(&server);
        let page = browser.open("/tools/warder/sign-in").await;
        let fields = [("email", email), ("password", PASSWORD)];
        let page = browser.submit(&page, "Sign in", &fields).await;
        assert_eq!(page.status, status, "{email}");
    }
    assert!(mail.is_empty());
}

/// The address in the link to confirm a new address, which is the next email.
async fn link_to_move(server: &TestServer, mail: &mut MailServer, to: &str) -> String {
    let email = mail.next().await;
    assert_eq!(email.recipient, to);
    assert_eq!(email.subject, "Confirm your new address for Warder");
    address(server, &email.link())
}

/// Lets someone join through an Invitation that is emailed, and returns their browser.
async fn join_by_email(
    server: &TestServer,
    mail: &mut MailServer,
    owner: &mut Browser,
    (name, email): (&str, &str),
) -> Browser {
    let link = invite_by_email(server, mail, owner, email).await;
    let (browser, dashboard) = accept(server, &link, name).await;
    dashboard.shows("<h1>Dashboard</h1>");
    browser
}

async fn invite_by_email(
    server: &TestServer,
    mail: &mut MailServer,
    owner: &mut Browser,
    email: &str,
) -> String {
    let members = owner.open("/members").await;
    let fields = [("email", email), ("role", "viewer")];
    owner.submit(&members, "Send Invitation", &fields).await;
    address(server, &mail.next().await.link())
}

/// The page without what differs between two that say the same: the address, and the token of its forms.
fn without(page: &Page, email: &str) -> String {
    let token = page.field("form_token").attributes["value"].clone();
    page.html.replace(email, "").replace(&token, "")
}

#[tokio::test]
async fn only_the_mailbox_learns_that_an_address_has_a_user() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let mut vera = join_by_email(&server, &mut mail, &mut amira, ("Vera", VERA)).await;

    let taken = ask_to_move(&mut vera, "Amira@example.com").await;
    let told = mail.next().await;
    let free = ask_to_move(&mut vera, NOOR).await;
    link_to_move(&server, &mut mail, NOOR).await;

    taken.shows("Open the link that was emailed to amira@example.com");
    assert_eq!(without(&taken, AMIRA), without(&free, NOOR));
    assert_eq!(told.recipient, AMIRA);
    assert_eq!(told.subject, "This address has a Warder sign-in already");
    assert!(
        told.text.contains("vera@example.com asked"),
        "{}",
        told.text
    );
    assert!(!told.text.contains("/account/email/"), "{}", told.text);
    // It also looks the same if the mail server refuses the email.
    mail.reply("RCPT", "550 5.1.1 Nobody here");
    let taken = ask_to_move(&mut vera, AMIRA).await;
    taken.shows("The link to amira@example.com was not sent.");
    let free = ask_to_move(&mut vera, NOOR).await;
    assert_eq!(without(&taken, AMIRA), without(&free, NOOR));

    vera.open("/").await.shows(VERA);
    for email in [AMIRA, VERA] {
        sign_in(&server, email).await.1.shows("<h1>Dashboard</h1>");
    }
}

#[tokio::test]
async fn of_two_users_who_want_the_same_address_the_first_to_confirm_gets_it() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let mut vera = join_by_email(&server, &mut mail, &mut amira, ("Vera", VERA)).await;
    ask_to_move(&mut amira, NOOR).await;
    let amiras = link_to_move(&server, &mut mail, NOOR).await;
    ask_to_move(&mut vera, NOOR).await;
    let veras = link_to_move(&server, &mut mail, NOOR).await;

    // Both open it before either confirms.
    let opened = [amira.open(&amiras).await, vera.open(&veras).await];
    let confirming = [amira.clone(), vera.clone()].into_iter().zip(opened);
    let confirming = confirming.map(|(mut browser, page)| {
        tokio::spawn(async move { browser.submit(&page, "Use this address", &[]).await })
    });
    let mut pages = Vec::new();
    // Started together, and only then awaited.
    for confirming in confirming.collect::<Vec<_>>() {
        pages.push(soon(confirming).await.unwrap());
    }

    let won = pages.iter().position(|page| page.status == 200).unwrap();
    let (old, other) = [(AMIRA, VERA), (VERA, AMIRA)][won];
    refuses(
        &pages[1 - won],
        409,
        "Someone else signs in with this address",
    );
    assert_eq!(mail.next().await.recipient, old);
    assert!(mail.is_empty());
    // Whoever was late has what they had.
    let (loser, link) = match won {
        0 => (&mut vera, &veras),
        _ => (&mut amira, &amiras),
    };
    loser.open("/").await.shows(other);
    let late = loser.open(link).await;
    refuses(&late, 409, "Someone else signs in with this address");
    sign_in(&server, other).await.1.shows("<h1>Dashboard</h1>");
    sign_in(&server, NOOR).await.1.shows("<h1>Dashboard</h1>");
}

#[tokio::test]
async fn moving_to_an_invited_address_ends_the_invitation() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let invitation = invite_by_email(&server, &mut mail, &mut amira, NOOR).await;
    let other = invite_by_email(&server, &mut mail, &mut amira, VERA).await;
    let mut visitor = Browser::new(&server);
    let offer = visitor.open(&invitation).await;
    ask_to_move(&mut amira, NOOR).await;
    let link = link_to_move(&server, &mut mail, NOOR).await;
    let confirm = amira.open(&link).await;
    visitor.open(&invitation).await.shows("Join");

    let moved = amira.submit(&confirm, "Use this address", &[]).await;

    moved.shows("Your address is now noor@example.com.");
    let ended = "This Invitation does not work any more";
    refuses(&visitor.open(&invitation).await, 410, ended);
    let fields = [("name", "Noor"), ("password", PASSWORD)];
    refuses(&visitor.submit(&offer, "Join", &fields).await, 410, ended);
    let members = amira.open("/members").await;
    let open = members.section("Open Invitations").unwrap();
    assert!(open.contains(VERA) && !open.contains(NOOR), "{open}");
    accept(&server, &other, "Vera").await.1.shows("Vera");
    assert_eq!(mail.next().await.recipient, AMIRA);

    // The other way round, whoever joined first has the address.
    let invitation = invite_by_email(&server, &mut mail, &mut amira, "hana@example.com").await;
    ask_to_move(&mut amira, "hana@example.com").await;
    let link = link_to_move(&server, &mut mail, "hana@example.com").await;
    let confirm = amira.open(&link).await;
    accept(&server, &invitation, "Hana").await.1.shows("Hana");
    let late = amira.submit(&confirm, "Use this address", &[]).await;
    refuses(&late, 409, "Someone else signs in with this address");
    amira.open("/").await.shows(NOOR);
}

#[tokio::test]
async fn links_that_went_to_the_old_address_end_with_it() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let reset = reset_link(&server, &mut mail, AMIRA).await;
    let recovery = address(&server, &recovery_link(server.data_dir(), AMIRA).await);
    ask_to_move(&mut amira, NOOR).await;
    let link = link_to_move(&server, &mut mail, NOOR).await;
    let mut visitor = Browser::new(&server);
    let page = visitor.open(&reset).await;
    page.shows("For amira@example.com.");
    let confirm = amira.open(&link).await;
    amira.submit(&confirm, "Use this address", &[]).await;
    assert_eq!(mail.next().await.recipient, AMIRA);

    let fields = [("password", NEW_PASSWORD)];
    let ended = visitor.submit(&page, "Set password", &fields).await;
    refuses(&ended, 410, "This link does not work any more");
    // That one was given to someone at the server, whatever the address is.
    let page = visitor.open(&recovery).await;
    page.shows("For noor@example.com.");
}

#[tokio::test]
async fn a_new_password_ends_the_link_to_another_address() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    ask_to_move(&mut amira, NOOR).await;
    let link = link_to_move(&server, &mut mail, NOOR).await;
    let typed = [("current_password", PASSWORD), ("new_password", PASSWORD)];
    let changed = change(&mut amira, "Change password", &typed).await;
    assert!(!changed.html.contains(NOOR));
    let ended = "This link does not work any more";
    refuses(&amira.open(&link).await, 410, ended);

    ask_to_move(&mut amira, NOOR).await;
    let link = link_to_move(&server, &mut mail, NOOR).await;
    let reset = reset_link(&server, &mut mail, AMIRA).await;
    let mut visitor = Browser::new(&server);
    let page = visitor.open(&reset).await;
    let fields = [("password", PASSWORD)];
    visitor.submit(&page, "Set password", &fields).await;
    let (mut amira, _) = sign_in(&server, AMIRA).await;
    refuses(&amira.open(&link).await, 410, ended);
}

#[tokio::test]
async fn the_link_works_only_for_whoever_asked_for_it() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let mut vera = join_by_email(&server, &mut mail, &mut amira, ("Vera", VERA)).await;
    ask_to_move(&mut amira, NOOR).await;
    let link = link_to_move(&server, &mut mail, NOOR).await;
    let confirm = amira.open(&link).await;

    // Whoever reads the mail at a mistyped address could else take the sign-in over.
    let mut visitor = Browser::new(&server);
    let page = visitor.open(&link).await;
    page.shows("<h1>Sign in</h1>");
    assert!(!page.html.contains(AMIRA));
    let (action, mut fields) = confirm.form("Use this address");
    for browser in [&mut visitor, &mut vera] {
        let own = browser.open("/password").await;
        let token = own.field("form_token").attributes["value"].clone();
        fields.insert("form_token".to_owned(), token);
        let refused = browser.post(&action, &fields).await;
        assert!(refused.address == "/sign-in" || refused.status == 410);
    }
    let refused = vera.open(&link).await;
    refuses(&refused, 410, "This link does not work any more");
    amira.open("/").await.shows(AMIRA);

    // In another browser, signing in leads on to it.
    let fields = [("email", AMIRA), ("password", PASSWORD)];
    let confirm = visitor.submit(&page, "Sign in", &fields).await;
    let moved = visitor.submit(&confirm, "Use this address", &[]).await;
    moved.shows("Your address is now noor@example.com.");
    amira.open("/").await.shows(NOOR);
}

#[tokio::test]
async fn the_link_works_for_one_hour_and_until_there_is_another_of_at_most_five() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let mut vera = join_by_email(&server, &mut mail, &mut amira, ("Vera", VERA)).await;
    ask_to_move(&mut vera, NOOR).await;
    let first = link_to_move(&server, &mut mail, NOOR).await;
    ask_to_move(&mut vera, "vera@example.org").await;
    let second = link_to_move(&server, &mut mail, "vera@example.org").await;
    let ended = "This link does not work any more";
    refuses(&vera.open(&first).await, 410, ended);
    server.clock.advance(HOUR - Duration::from_secs(1));
    let confirm = vera.open(&second).await;
    confirm.shows("vera@example.org");
    server.clock.advance(Duration::from_secs(1));
    refuses(&vera.open(&second).await, 410, ended);
    let late = vera.submit(&confirm, "Use this address", &[]).await;
    refuses(&late, 410, ended);
    let account = vera.open("/account").await;
    assert!(!account.html.contains("vera@example.org"));

    // Nobody can fill a mailbox, whether the address has a User or not, and a new password does not start the count anew.
    for number in 0..5 {
        let email = [AMIRA, NOOR][number % 2];
        ask_to_move(&mut vera, email).await.shows("was emailed to");
        assert_eq!(mail.next().await.recipient, email);
        let typed = [("current_password", PASSWORD), ("new_password", PASSWORD)];
        change(&mut vera, "Change password", &typed).await;
    }
    for email in [AMIRA, NOOR] {
        let refused = ask_to_move(&mut vera, email).await;
        refuses(&refused, 422, "You have asked for 5 links within an hour.");
    }
    ask_to_move(&mut amira, NOOR).await;
    link_to_move(&server, &mut mail, NOOR).await;
    server.clock.advance(HOUR);
    ask_to_move(&mut vera, NOOR).await;
    link_to_move(&server, &mut mail, NOOR).await;
    assert!(mail.is_empty());
}

#[tokio::test]
async fn the_account_says_what_became_of_the_email() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    mail.hang("RCPT");
    let mut asking = amira.clone();
    let asking = tokio::spawn(async move { ask_to_move(&mut asking, NOOR).await });
    let in_seconds = |seconds| server.clock.now() + Duration::from_secs(seconds);
    let awaited = [in_seconds(3), in_seconds(10)];
    soon(async {
        while !awaited
            .iter()
            .all(|it| server.clock.deadlines().contains(it))
        {
            tokio::task::yield_now().await;
        }
    })
    .await;
    server.clock.advance(Duration::from_secs(3));
    let page = soon(asking).await.unwrap();
    page.shows("The link to noor@example.com is still being sent.");
    server.clock.advance(Duration::from_secs(7));
    let not_sent = "The link to noor@example.com was not sent.";
    open_until_it_shows(&mut amira, "/account", not_sent).await;

    // Also after a restart.
    mail.recover();
    let server = server.stop().await.start().await;
    let mut amira = amira.on(&server);
    amira.open("/account").await.shows(not_sent);
    ask_to_move(&mut amira, NOOR).await;
    let emailed = "Open the link that was emailed to noor@example.com";
    let server = server.stop().await.start().await;
    let mut amira = amira.on(&server);
    amira.open("/account").await.shows(emailed);
    assert_eq!(mail.next().await.recipient, NOOR);
    assert!(mail.is_empty());
}

#[tokio::test]
async fn without_a_mail_server_the_address_stays_and_the_page_says_why() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let account = amira.open("/account").await;
    let section = account.section("Email address").unwrap();
    assert!(section.contains(AMIRA), "{section}");
    assert!(
        section.contains("this server cannot send email"),
        "{section}"
    );
    assert!(!account.offers("Email me a link"));

    let token = account.field("form_token").attributes["value"].clone();
    let fields = [
        ("form_token", token.as_str()),
        ("email", NOOR),
        ("password", PASSWORD),
    ];
    let page = amira.post_all("/account/email", &fields).await;
    page.shows("this server cannot send email");
    assert!(!page.html.contains(NOOR));
}
