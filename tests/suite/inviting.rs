//! Invitations, the list of Members, and how someone joins.

use std::time::Duration;

use crate::support::{
    browser::{Browser, Page},
    mail::MailServer,
    people::{PASSWORD, accept, invite, join, set_up, shown_link},
    sdk::open_until_it_shows,
    server::TestServer,
    soon,
};

const HANA: &str = "hana@example.com";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The Members in the list, or the open Invitations: each row as a person reads it.
fn rows(page: &Page, title: &str) -> Vec<String> {
    let Some((_, section)) = page.html.split_once(&format!(">{title}</h2>")) else {
        return Vec::new();
    };
    let section = section.split("</section>").next().unwrap();
    let rows = section.split("<li").skip(1);
    rows.map(|row| {
        // Without what can be done with it.
        let row = row.split("<div class=\"key-actions\">").next().unwrap();
        let texts = row
            .split('<')
            .map(|it| it.split_once('>').map_or("", |it| it.1));
        let text = texts.collect::<Vec<_>>().join(" ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    })
    .collect()
}

fn members(page: &Page) -> Vec<String> {
    rows(page, "Members")
}

fn invitations(page: &Page) -> Vec<String> {
    rows(page, "Open Invitations")
}

#[track_caller]
fn has_ended(page: &Page) {
    assert_eq!(page.status, 410, "{}", page.html);
    assert!(page.html.contains("This Invitation does not work any more"));
}

async fn sign_in(server: &TestServer, email: &str) -> (Browser, Page) {
    let mut browser = Browser::new(server);
    let page = browser.open("/sign-in").await;
    let fields = [("email", email), ("password", PASSWORD)];
    let page = browser.submit(&page, "Sign in", &fields).await;
    (browser, page)
}

#[tokio::test]
async fn someone_joins_with_a_name_and_a_password_and_gets_the_role_of_the_invitation() {
    let server = TestServer::start().await;
    let (mut owner, dashboard) = set_up(&server).await;
    let organisation = dashboard.link_in_rail("Organisation").unwrap();
    let page = owner.open(&organisation).await;
    page.shows("aria-label=\"Organisation\"");
    assert_eq!(page.link("Members").unwrap(), page.address);

    for (name, email, role, shown) in [
        ("Vera", "vera@example.com", "viewer", "Viewer"),
        ("Colin", "colin@example.com", "contributor", "Contributor"),
        ("Ada", "ada@example.com", "admin", "Admin"),
        ("Otto", "otto@example.com", "owner", "Owner"),
    ] {
        let typed = format!(" {} ", email.to_uppercase());
        let invited = invite(&mut owner, &typed, role).await;
        assert_eq!(invited.status, 200, "{}", invited.html);
        let address = shown_link(&server, &invited);
        let mut browser = Browser::new(&server);
        let invitation = browser.open(&address).await;
        invitation.shows("Join Acme &#38; Sons");
        invitation.shows("Amira Khan");
        invitation.shows(shown);
        assert_eq!(invitation.field("email").attributes["value"], email);

        // It is for this address only, whatever the form says.
        let fields = [
            ("name", name),
            ("password", PASSWORD),
            ("email", "mallory@example.com"),
            ("role", "owner"),
        ];
        let dashboard = browser.submit(&invitation, "Join", &fields).await;
        assert_eq!(dashboard.address, "/");
        dashboard.shows(name);
        dashboard.shows(&format!("<span>{shown}</span>"));
        dashboard.shows(email);
        let (_, dashboard) = sign_in(&server, email).await;
        dashboard.shows("<h1>Dashboard</h1>");
    }
    let (_, refused) = sign_in(&server, "mallory@example.com").await;
    assert_eq!(refused.status, 422);
}

#[tokio::test]
async fn what_is_wrong_is_said_and_the_invitation_stays() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let invited = invite(&mut owner, HANA, "viewer").await;
    let mut browser = Browser::new(&server);
    let invitation = browser.open(&shown_link(&server, &invited)).await;

    let fields = [("name", " "), ("password", "too short")];
    let page = browser.submit(&invitation, "Join", &fields).await;
    assert_eq!(page.status, 422);
    assert!(page.html.contains("Enter a name."));
    assert!(page.html.contains("Use at least 12 characters."));
    let fields = [("name", "Hana \"H\" <3"), ("password", "too short")];
    let page = browser.submit(&page, "Join", &fields).await;
    assert_eq!(page.status, 422);
    assert_eq!(page.field("name").attributes["value"], fields[0].1);
    assert_eq!(page.field("password").attributes["value"], "");
    assert_eq!(invitations(&owner.open("/members").await).len(), 1);

    let fields = [("password", PASSWORD)];
    let dashboard = browser.submit(&page, "Join", &fields).await;
    dashboard.shows("Hana &#34;H&#34; &#60;3");

    for (typed, problem) in [
        ("hana", "Enter an email address"),
        ("", "Enter an email address"),
        (
            "a@example.com\r\nBcc: b@example.com",
            "Enter an email address",
        ),
        (HANA, "is a Member already"),
        ("Amira@example.com", "is a Member already"),
    ] {
        let refused = invite(&mut owner, typed, "admin").await;
        assert_eq!(refused.status, 422, "{typed:?}");
        assert!(refused.html.contains(problem), "{typed:?}");
        assert_eq!(refused.field("email").attributes["value"], typed);
        let chosen = "<option value=\"admin\" selected>";
        assert!(refused.html.contains(chosen), "{typed:?}");
        assert_eq!(invitations(&refused), [""; 0]);
    }
    assert_eq!(
        invite(&mut owner, "ida@example.com", "king").await.status,
        404
    );
}

#[tokio::test]
async fn an_invitation_works_once() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let address = shown_link(&server, &invite(&mut owner, HANA, "viewer").await);
    let mut people = Vec::new();
    for number in 0..6 {
        let mut browser = Browser::new(&server);
        let invitation = browser.open(&address).await;
        people.push(tokio::spawn(async move {
            let name = format!("Person {number}");
            let fields = [("name", name.as_str()), ("password", PASSWORD)];
            browser.submit(&invitation, "Join", &fields).await
        }));
    }
    let mut joined = 0;
    for person in people {
        let page = person.await.unwrap();
        if page.status == 200 {
            joined += 1;
        } else {
            has_ended(&page);
        }
    }
    assert_eq!(joined, 1);
    has_ended(&Browser::new(&server).open(&address).await);
    has_ended(&Browser::new(&server).open("/invitations/never").await);
    assert_eq!(members(&owner.open("/members").await).len(), 2);
}

#[tokio::test]
async fn an_invitation_lasts_seven_days() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let address = shown_link(&server, &invite(&mut owner, HANA, "viewer").await);
    let mut browser = Browser::new(&server);
    server.clock.advance(7 * DAY - Duration::from_secs(1));
    let invitation = browser.open(&address).await;
    invitation.shows("expires 8 Jan 2030, 00:00 UTC");
    let (mut owner, _) = sign_in(&server, "amira@example.com").await;
    let before = owner.open("/members").await;
    assert_eq!(
        invitations(&before),
        ["hana@example.com Viewer Invited by Amira Khan. Expires 8 Jan 2030, 00:00 UTC."]
    );

    server.clock.advance(Duration::from_secs(1));
    has_ended(&browser.open(&address).await);
    let fields = [("name", "Hana"), ("password", PASSWORD)];
    has_ended(&browser.submit(&invitation, "Join", &fields).await);
    assert_eq!(invitations(&owner.open("/members").await), [""; 0]);
    assert_eq!(owner.submit(&before, "New link", &[]).await.status, 404);

    // The same address can be invited again, with another Role.
    let again = shown_link(&server, &invite(&mut owner, HANA, "admin").await);
    let (_, dashboard) = accept(&server, &again, "Hana").await;
    dashboard.shows("<span>Admin</span>");
}

#[tokio::test]
async fn a_new_link_replaces_the_one_before_and_a_revoked_one_ends() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let invited = invite(&mut owner, HANA, "contributor").await;
    let first = shown_link(&server, &invited);
    // It is shown once.
    let list = owner.open("/members").await;
    assert_eq!(list.code(), [""; 0]);
    assert!(!list.html.contains(&first));
    let twice = invite(&mut owner, HANA, "viewer").await;
    assert_eq!(twice.status, 422);
    assert!(twice.html.contains("has an open Invitation"));

    server.clock.advance(6 * DAY);
    let renewed = owner.submit(&list, "New link", &[]).await;
    let second = shown_link(&server, &renewed);
    let expected =
        "hana@example.com Contributor Invited by Amira Khan. Expires 14 Jan 2030, 00:00 UTC.";
    assert_eq!(invitations(&renewed), [expected]);
    let mut browser = Browser::new(&server);
    has_ended(&browser.open(&first).await);
    let invitation = browser.open(&second).await;
    invitation.shows("Join Acme");

    let revoked = owner.submit(&renewed, "Revoke Invitation", &[]).await;
    assert_eq!((revoked.status, &*revoked.address), (200, "/members"));
    assert_eq!(invitations(&revoked), [""; 0]);
    has_ended(&browser.open(&second).await);
    let fields = [("name", "Hana"), ("password", PASSWORD)];
    has_ended(&browser.submit(&invitation, "Join", &fields).await);
    // Someone else was quicker.
    let again = owner.submit(&renewed, "Revoke Invitation", &[]).await;
    assert_eq!(again.status, 200);
    assert_eq!(owner.submit(&renewed, "New link", &[]).await.status, 404);
}

#[tokio::test]
async fn an_admin_has_no_say_about_owners() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let mut admin = join(&server, &mut owner, ("Ada", "ada@example.com"), "admin").await;

    let page = admin.open("/members").await;
    for role in ["viewer", "contributor", "admin"] {
        assert!(page.html.contains(&format!("<option value=\"{role}\"")));
    }
    assert!(!page.html.contains("<option value=\"owner\""));
    let refused = invite(&mut admin, HANA, "owner").await;
    assert_eq!(refused.status, 403);
    assert!(refused.html.contains("Your Role does not allow this"));

    // A new link for an Owner's Invitation would make the Admin an Owner.
    let invited = invite(&mut owner, HANA, "owner").await;
    let address = shown_link(&server, &invited);
    let seen = admin.open("/members").await;
    assert_eq!(invitations(&seen).len(), 1);
    let token = seen.field("form_token").attributes["value"].clone();
    for button in ["New link", "Revoke Invitation"] {
        assert!(!seen.offers(button), "{button}");
        let (action, mut fields) = invited.form(button);
        fields.insert("form_token".to_owned(), token.clone());
        let refused = admin.post(&action, &fields).await;
        assert_eq!(refused.status, 403, "{button}");
        assert!(refused.html.contains("Your Role does not allow this"));
    }
    assert_eq!(invite(&mut admin, HANA, "viewer").await.status, 422);
    let (_, dashboard) = accept(&server, &address, "Hana").await;
    dashboard.shows("<span>Owner</span>");
    join(&server, &mut admin, ("Ben", "ben@example.com"), "admin").await;
}

#[tokio::test]
async fn every_member_sees_the_members_and_only_owners_and_admins_the_invitations() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    let mut ada = join(&server, &mut owner, ("Ada", "ada@example.com"), "admin").await;
    let colin = ("Colin", "colin@example.com");
    let colin = join(&server, &mut owner, colin, "contributor").await;
    let vera = join(
        &server,
        &mut owner,
        ("Vera <3", "vera@example.com"),
        "viewer",
    )
    .await;
    invite(&mut ada, HANA, "viewer").await;

    let everyone = [
        ("Ada", "Admin ada@example.com"),
        ("Amira Khan", "Owner amira@example.com"),
        ("Colin", "Contributor colin@example.com"),
        ("Vera &#60;3", "Viewer vera@example.com"),
    ];
    let browsers = [
        (ada, "Ada", true),
        (owner.clone(), "Amira Khan", true),
        (colin, "Colin", false),
        (vera, "Vera &#60;3", false),
    ];
    for (mut browser, own, sees) in browsers {
        let expected = everyone.map(|(name, rest)| {
            let you = if name == own { " (you)" } else { "" };
            format!("{name}{you} {rest}")
        });
        // Also if they know the address that leads there after an Invitation.
        for address in ["/members", "/members?invited=5", "/members?invited=x"] {
            let page = browser.open(address).await;
            assert_eq!(members(&page), expected);
            assert_eq!(page.html.contains(HANA), sees);
            assert_eq!(page.html.contains("Open Invitations"), sees);
            assert_eq!(page.offers("Create Invitation"), sees);
        }
    }

    // The Invitation says who made it, also when they have left.
    let server = server.stop().await.without_member("ada@example.com").await;
    let server = server.start().await;
    let page = owner.on(&server).open("/members").await;
    assert_eq!(members(&page).len(), 3);
    assert!(invitations(&page)[0].contains("Invited by Ada."));
}

/// Has `inviter` send an Invitation by email, and returns the page that they see then.
async fn send(inviter: &mut Browser, email: &str, role: &str) -> Page {
    let members = inviter.open("/members").await;
    let fields = [("email", email), ("role", role)];
    inviter.submit(&members, "Send Invitation", &fields).await
}

#[tokio::test]
async fn with_a_mail_server_the_link_is_emailed_and_never_shown() {
    let mut mail = MailServer::start();
    let base_url = "https://example.com/tools/warder";
    let server = TestServer::start_with_mail_at(&mail, base_url).await;
    let (mut owner, _) = set_up(&server).await;
    let page = owner.open("/members").await;
    let fields = [("email", HANA), ("role", "admin")];
    let sent = owner.submit(&page, "Send Invitation", &fields).await;
    sent.shows("Invitation emailed to hana@example.com.");
    let email = mail.next().await;
    assert_eq!((&*email.recipient, &*email.to), (HANA, HANA));
    assert_eq!(email.subject, "Join Acme & Sons on Warder");
    let invited = "Amira Khan invited you to join Acme & Sons as an Admin, on Warder at \
        https://example.com/tools/warder/";
    assert!(email.text.contains(invited), "{}", email.text);
    assert!(email.text.contains("within 7 days"));
    let first = email.link();
    assert!(first.starts_with("https://example.com/tools/warder/invitations/"));

    let resent = owner.submit(&sent, "Resend", &[]).await;
    resent.shows("Invitation emailed to hana@example.com.");
    let second = mail.next().await.link();
    for page in [&sent, &resent, &owner.open("/members").await] {
        assert_eq!(page.status, 200);
        assert_eq!(page.code(), [""; 0]);
        for link in [&first, &second] {
            assert!(!page.html.contains(link.rsplit_once('/').unwrap().1));
        }
        let expected = "hana@example.com Admin Emailed Invited by Amira Khan. \
            Expires 8 Jan 2030, 00:00 UTC.";
        assert_eq!(invitations(page), [expected]);
    }
    let address = |link: &str| link.strip_prefix(server.origin()).unwrap().to_owned();
    has_ended(&Browser::new(&server).open(&address(&first)).await);
    let (_, dashboard) = accept(&server, &address(&second), "Hana").await;
    assert_eq!(dashboard.address, "/tools/warder/");
    dashboard.shows("<span>Admin</span>");
}

#[tokio::test]
async fn an_invitation_that_the_mail_server_refuses_is_marked_until_it_is_sent() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut owner, _) = set_up(&server).await;
    mail.reply("RCPT", "550 5.1.1 Nobody here");
    let refused = send(&mut owner, HANA, "viewer").await;
    refused.shows("The Invitation to hana@example.com was not sent.");
    assert_eq!(refused.code(), [""; 0]);
    // Whoever looks later learns it too, also after a restart.
    let not_sent = "hana@example.com Viewer Not sent Invited by";
    assert!(invitations(&owner.open("/members").await)[0].starts_with(not_sent));
    let server = server.stop().await.start().await;
    let mut owner = owner.on(&server);
    let page = owner.open("/members").await;
    assert!(invitations(&page)[0].starts_with(not_sent));

    mail.recover();
    let sent = owner.submit(&page, "Resend", &[]).await;
    sent.shows("Invitation emailed to hana@example.com.");
    assert_eq!(mail.next().await.recipient, HANA);
    let server = server.stop().await.start().await;
    let page = owner.on(&server).open("/members").await;
    assert!(invitations(&page)[0].starts_with("hana@example.com Viewer Emailed "));
}

/// Does the same as [`send`] while the mail server hangs, and lets the 3 seconds pass that the page waits for it. If
/// `is_next`, no other email is before it, so Warder talks to the mail server by then.
async fn send_in_vain(
    server: &TestServer,
    inviter: &Browser,
    email: &'static str,
    is_next: bool,
) -> Page {
    let mut inviter = inviter.clone();
    let until = |seconds| server.clock.now() + Duration::from_secs(seconds);
    let awaited = if is_next {
        vec![until(3), until(10)]
    } else {
        vec![until(3)]
    };
    let sending = tokio::spawn(async move { send(&mut inviter, email, "viewer").await });
    soon(async {
        let is_awaited = |it| server.clock.deadlines().contains(it);
        while !awaited.iter().all(is_awaited) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    server.clock.advance(Duration::from_secs(3));
    soon(sending).await.unwrap()
}

#[tokio::test]
async fn a_mail_server_that_hangs_holds_up_the_page_for_three_seconds_only() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut owner, _) = set_up(&server).await;
    mail.hang("RCPT");
    let page = send_in_vain(&server, &owner, HANA, true).await;
    page.shows("The Invitation to hana@example.com is still being sent.");
    assert!(invitations(&page)[0].starts_with("hana@example.com Viewer Being sent "));

    // One that is revoked while it waits is not sent at all.
    let ida = send_in_vain(&server, &owner, "ida@example.com", false).await;
    let (first, second) = ida.html.split_once("<b>ida@example.com</b> <span").unwrap();
    assert!(first.contains("<b>hana@example.com</b> <span"));
    let (_, action) = second.split_once("action=\"").unwrap();
    let resend = action.split('"').next().unwrap();
    let revoke = resend.replace("/resend", "/revoke");
    let (_, fields) = ida.form("Revoke Invitation");
    let revoked = owner.post(&revoke, &fields).await;
    assert_eq!(invitations(&revoked).len(), 1);

    // Warder gives up after 10 seconds in all, and the same page says so when it is opened again.
    server.clock.advance(Duration::from_secs(4));
    mail.recover();
    let failed = open_until_it_shows(&mut owner, &page.address, "was not sent.").await;
    assert!(invitations(&failed)[0].starts_with("hana@example.com Viewer Not sent "));
    let last = send(&mut owner, "last@example.com", "viewer").await;
    last.shows("Invitation emailed to last@example.com.");
    assert_eq!(mail.next().await.recipient, "last@example.com");
    assert!(mail.is_empty());
}

#[tokio::test]
async fn an_invitation_that_is_dropped_before_its_turn_is_marked_as_not_sent() {
    let mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (owner, _) = set_up(&server).await;
    mail.hang("CONNECT");
    send_in_vain(&server, &owner, HANA, true).await;
    // As many as can wait.
    let mut visitor = Browser::new(&server);
    let forgot = visitor.open("/password").await;
    for _ in 0..100 {
        let fields = [("email", "nobody@example.com")];
        let asked = visitor.submit(&forgot, "Email me a link", &fields).await;
        asked.shows("Check your email");
    }
    let dropped = send(&mut owner.clone(), "ida@example.com", "viewer").await;
    dropped.shows("The Invitation to ida@example.com was not sent.");

    // The other is lost when the server stops, because the link is nowhere but in the email.
    let clock = server.clock.clone();
    let stopping = tokio::spawn(server.stop());
    let give_up_at = clock.now() + Duration::from_secs(5);
    soon(async {
        while !clock.deadlines().contains(&give_up_at) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    clock.advance(Duration::from_secs(5));
    let server = soon(stopping).await.unwrap().start().await;
    let page = owner.on(&server).open("/members").await;
    let open = invitations(&page);
    assert_eq!(open.len(), 2);
    assert!(open.iter().all(|it| it.contains(" Not sent ")), "{open:?}");
}
