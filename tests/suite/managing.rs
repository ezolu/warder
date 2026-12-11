//! Changing the Roles of Members, removing them, and leaving.

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use url::form_urlencoded;

use crate::support::{
    browser::{Browser, Page},
    people::{PASSWORD, invite, join, manage, row_of, set_up, sign_in},
    process::recovery_link,
    sdk::create_project,
    server::TestServer,
    soon,
};

const AMIRA: &str = "amira@example.com";
const ADA: &str = "ada@example.com";
const COLIN: &str = "colin@example.com";
const OTTO: &str = "otto@example.com";

/// The Role that the list on `page` shows for `email`.
#[track_caller]
fn role_of(page: &Page, email: &str) -> String {
    let row = row_of(page, email).html;
    let (_, role) = row.split_once("<span class=\"badge\">").unwrap();
    role.split('<').next().unwrap().to_owned()
}

/// The Role that the side rail shows to whoever uses `browser`.
async fn own_role(browser: &mut Browser) -> String {
    let dashboard = browser.open("/").await;
    let roles = ["Viewer", "Contributor", "Admin", "Owner"];
    let mut roles = roles.into_iter();
    let role = roles.find(|role| dashboard.html.contains(&format!("<span>{role}</span>")));
    role.unwrap_or_else(|| panic!("{}: {}", dashboard.address, dashboard.html))
        .to_owned()
}

/// Sends what `form` has with `button` from `browser`, which was not offered it.
async fn send_unoffered(
    browser: &mut Browser,
    form: &Page,
    button: &str,
    values: &[(&str, &str)],
) -> Page {
    let (action, mut fields) = form.form(button);
    let own = browser.open("/members").await;
    let token = own.field("form_token").attributes["value"].clone();
    fields.insert("form_token".to_owned(), token);
    for (name, value) in values {
        fields.insert((*name).to_owned(), (*value).to_owned());
    }
    browser.post(&action, &fields).await
}

#[tokio::test]
async fn an_owner_changes_any_role_from_the_next_request_on() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut colin = join(&server, &mut amira, ("Colin <3", COLIN), "viewer").await;

    for (stored, shown, article) in [
        ("admin", "Admin", "an Admin"),
        ("contributor", "Contributor", "a Contributor"),
        ("viewer", "Viewer", "a Viewer"),
    ] {
        let fields = [("role", stored)];
        let saved = manage(&mut amira, COLIN, "Save Role", &fields).await;
        saved.shows(&format!("<b>Colin &#60;3 is now {article}.</b>"));
        assert_eq!(role_of(&saved, COLIN), shown);
        assert_eq!(own_role(&mut colin).await, shown);
        let members = colin.open("/members").await;
        assert_eq!(members.offers("Create Invitation"), stored == "admin");
    }

    // An Owner is made only after it was said what that means.
    let members = amira.open("/members").await;
    let row = row_of(&members, COLIN);
    assert!(row.html.contains("They can do everything you can"));
    let made = amira.submit(&row, "Make Owner", &[]).await;
    made.shows("<b>Colin &#60;3 is now an Owner.</b>");
    assert_eq!(own_role(&mut colin).await, "Owner");

    // Either of them can now change the other, or step down.
    let members = colin.open("/members").await;
    let row = row_of(&members, COLIN);
    assert!(row.html.contains("You become an Admin at once."));
    let stepped_down = colin.submit(&row, "Step down to Admin", &[]).await;
    stepped_down.shows("<b>You are now an Admin.</b>");
    assert_eq!(own_role(&mut colin).await, "Admin");
    manage(&mut amira, COLIN, "Make Owner", &[]).await;
    let fields = [("role", "viewer")];
    manage(&mut colin, AMIRA, "Save Role", &fields).await;
    assert_eq!(own_role(&mut amira).await, "Viewer");

    let strange = manage(&mut colin, AMIRA, "Save Role", &[("role", "king")]).await;
    assert_eq!(strange.status, 404);
}

#[tokio::test]
async fn an_admin_changes_the_roles_of_those_below_owner() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut ada = join(&server, &mut amira, ("Ada", ADA), "admin").await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "viewer").await;
    join(&server, &mut amira, ("Otto", OTTO), "owner").await;

    for role in ["contributor", "admin", "viewer"] {
        manage(&mut ada, COLIN, "Save Role", &[("role", role)])
            .await
            .shows("Colin is now");
    }
    let seen = ada.open("/members").await;
    for email in [AMIRA, OTTO] {
        assert!(!row_of(&seen, email).html.contains("<button"), "{email}");
    }
    assert!(!seen.offers("Make Owner"));

    let offered = amira.open("/members").await;
    let of_otto = row_of(&offered, OTTO);
    let of_colin = row_of(&offered, COLIN);
    for role in ["viewer", "owner"] {
        let fields = [("role", role)];
        let refused = send_unoffered(&mut ada, &of_otto, "Save Role", &fields).await;
        assert_eq!(refused.status, 403, "{role}");
    }
    let refused = send_unoffered(&mut ada, &of_colin, "Make Owner", &[]).await;
    assert_eq!(refused.status, 403);
    let fields = [("role", "admin")];
    let refused = send_unoffered(&mut colin, &of_colin, "Save Role", &fields).await;
    assert_eq!(refused.status, 403);
    let members = amira.open("/members").await;
    let roles = [AMIRA, ADA, COLIN, OTTO].map(|email| role_of(&members, email));
    assert_eq!(roles, ["Owner", "Admin", "Viewer", "Owner"]);
}

#[tokio::test]
async fn removing_a_member_ends_their_sessions_at_once_and_deletes_their_user() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    create_project(&mut amira, "Shop").await;
    let mut ada = join(&server, &mut amira, ("Ada", ADA), "admin").await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "contributor").await;
    let (mut on_phone, _) = sign_in(&server, COLIN).await;
    let stream = colin.open("/logs?view=stream").await;
    let mut live = colin.watch(&stream).await;
    // With another Role, the script has to ask anew.
    manage(&mut ada, COLIN, "Save Role", &[("role", "viewer")]).await;
    assert!(live.next().await.is_none());
    let mut live = colin.watch(&stream).await;
    let reset = recovery_link(server.data_dir(), COLIN).await;

    let members = ada.open("/members").await;
    let row = row_of(&members, COLIN);
    for told in [
        "signed out everywhere at once, and their sign-in is deleted",
        "marked as a former Member",
        "they need a new Invitation",
    ] {
        assert!(row.html.contains(told), "{told}");
    }
    let removed = ada.submit(&row, "Remove Member", &[]).await;
    removed.shows("The Member was removed.");
    assert!(!removed.html.contains(COLIN));

    // Nothing has to arrive for that.
    assert!(live.next().await.is_none());
    for browser in [&mut colin, &mut on_phone] {
        assert_eq!(browser.open("/").await.address, "/sign-in");
    }
    assert_eq!(sign_in(&server, COLIN).await.1.status, 422);
    let reset = reset.strip_prefix(server.origin()).unwrap();
    assert_eq!(colin.open(reset).await.status, 410);

    // Someone else was quicker.
    let again = ada.submit(&row, "Remove Member", &[]).await;
    assert_eq!(again.status, 200);
    let fields = [("role", "viewer")];
    assert_eq!(ada.submit(&row, "Save Role", &fields).await.status, 404);

    // They can come back, as someone new.
    let mut colin = join(&server, &mut ada, ("Colin", COLIN), "viewer").await;
    assert_eq!(own_role(&mut colin).await, "Viewer");
}

#[tokio::test]
async fn who_may_remove_whom() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut ada = join(&server, &mut amira, ("Ada", ADA), "admin").await;
    let mut colin = join(&server, &mut amira, ("Colin", COLIN), "contributor").await;
    let mut otto = join(&server, &mut amira, ("Otto", OTTO), "owner").await;

    let offered = amira.open("/members").await;
    let of_otto = row_of(&offered, OTTO);
    let of_ada = row_of(&offered, ADA);
    for (browser, row) in [(&mut ada, &of_otto), (&mut colin, &of_ada)] {
        let refused = send_unoffered(browser, row, "Remove Member", &[]).await;
        assert_eq!(refused.status, 403);
    }
    // Leaving asks for the password, so nobody can go around that.
    for (browser, row) in [(&mut ada, &of_ada), (&mut otto, &of_otto)] {
        let sent_on = send_unoffered(browser, row, "Remove Member", &[]).await;
        assert_eq!((sent_on.status, &*sent_on.address), (200, "/account"));
        assert_eq!(browser.open("/").await.address, "/");
    }

    // An Admin removes another, and an Owner another Owner.
    let ben = "ben@example.com";
    join(&server, &mut ada, ("Ben", ben), "admin").await;
    manage(&mut ada, ben, "Remove Member", &[])
        .await
        .shows("The Member was removed.");
    amira.submit(&of_otto, "Remove Member", &[]).await;
    assert_eq!(otto.open("/").await.address, "/sign-in");
}

/// Begins to send the form with `button` on `page`, and returns once the server waits for the fields, with the
/// connection and the fields.
async fn begin(
    server: &TestServer,
    browser: &Browser,
    page: &Page,
    button: &str,
    typed: &[(&str, &str)],
) -> (TcpStream, String) {
    let (action, mut fields) = page.form(button);
    let typed = typed.iter();
    fields.extend(typed.map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
    let mut body = form_urlencoded::Serializer::new(String::new());
    let body = body.extend_pairs(fields).finish();
    let head = format!(
        "POST {action} HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nConnection: close\r\n\
        Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\
        Expect: 100-continue\r\n\r\n",
        server.address(),
        browser.cookie_header(),
        body.len(),
    );
    let mut connection = TcpStream::connect(server.address()).await.unwrap();
    connection.write_all(head.as_bytes()).await.unwrap();
    let mut answer = [0; 25];
    soon(connection.read_exact(&mut answer)).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 100 Continue\r\n\r\n");
    (connection, body)
}

async fn finish((mut connection, body): (TcpStream, String)) -> String {
    connection.write_all(body.as_bytes()).await.unwrap();
    let mut answer = String::new();
    soon(connection.read_to_string(&mut answer)).await.unwrap();
    answer
}

#[tokio::test]
async fn a_form_that_was_begun_before_counts_for_nothing_after() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut ada = join(&server, &mut amira, ("Ada", ADA), "admin").await;
    let members = ada.open("/members").await;
    let button = "Create Invitation";
    let typed = [("email", "friend@example.com"), ("role", "admin")];
    let first = begin(&server, &ada, &members, button, &typed).await;
    let second = begin(&server, &ada, &members, button, &typed).await;

    manage(&mut amira, ADA, "Save Role", &[("role", "viewer")]).await;
    let answer = finish(first).await;
    assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
    manage(&mut amira, ADA, "Remove Member", &[]).await;
    let answer = finish(second).await;
    assert!(answer.starts_with("HTTP/1.1 303 "), "{answer}");
    assert!(answer.contains("location: /sign-in\r\n"), "{answer}");
    let members = amira.open("/members").await;
    assert!(!members.html.contains("friend@example.com"));
}

#[tokio::test]
async fn a_member_leaves_after_confirming_with_their_password() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    for role in ["viewer", "contributor", "admin", "owner"] {
        let mut colin = join(&server, &mut amira, ("Colin", COLIN), role).await;
        let (mut on_phone, dashboard) = sign_in(&server, COLIN).await;
        let account = colin
            .open(&dashboard.link_in_rail("Account").unwrap())
            .await;
        for told in [
            "You are signed out everywhere, and your sign-in is deleted.",
            "marked as a former Member",
            "you need a new Invitation",
        ] {
            account.shows(told);
        }
        let too_long = "x".repeat(2000);
        for wrong in ["", "not my password", &too_long] {
            let fields = [("password", wrong)];
            let refused = colin.submit(&account, "Leave Organisation", &fields).await;
            assert_eq!(refused.status, 422);
            assert!(refused.html.contains("This password is wrong."));
            assert!(refused.html.contains("<details class=\"inline\" open>"));
            assert_eq!(refused.field("password").attributes["value"], "");
        }
        assert_eq!(on_phone.open("/").await.address, "/");

        let fields = [("password", PASSWORD)];
        let left = colin.submit(&account, "Leave Organisation", &fields).await;
        left.shows("You have left.");
        assert!(left.address.starts_with("/sign-in"));
        assert_eq!(colin.open("/").await.address, "/sign-in");
        assert_eq!(on_phone.open("/").await.address, "/sign-in");
        assert_eq!(sign_in(&server, COLIN).await.1.status, 422);
        assert!(!amira.open("/members").await.html.contains(COLIN));
    }
}

#[tokio::test]
async fn the_last_owner_stays_one() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut ada = join(&server, &mut amira, ("Ada", ADA), "admin").await;
    let mut otto = join(&server, &mut amira, ("Otto", OTTO), "owner").await;
    // Opened while there was another.
    let members = amira.open("/members").await;
    let own = row_of(&members, AMIRA);
    let of_otto = row_of(&members, OTTO);
    let own_for_otto = row_of(&otto.open("/members").await, AMIRA);
    let account = amira.open("/account").await;
    amira
        .submit(&of_otto, "Save Role", &[("role", "admin")])
        .await;

    let refused = amira.submit(&own, "Step down to Admin", &[]).await;
    assert_eq!(refused.status, 409);
    assert!(refused.html.contains("the Organisation needs an Owner"));
    let fields = [("password", PASSWORD)];
    let refused = amira.submit(&account, "Leave Organisation", &fields).await;
    assert_eq!(refused.status, 409);
    assert!(refused.html.contains("You are the only Owner"));
    for browser in [&mut ada, &mut otto] {
        let refused = send_unoffered(browser, &own_for_otto, "Remove Member", &[]).await;
        assert_eq!(refused.status, 403);
        let fields = [("role", "viewer")];
        let refused = send_unoffered(browser, &own_for_otto, "Save Role", &fields).await;
        assert_eq!(refused.status, 403);
    }
    assert_eq!(own_role(&mut amira).await, "Owner");

    // It is not offered either, and the pages say why.
    let row = row_of(&amira.open("/members").await, AMIRA);
    assert!(row.html.contains("The only Owner."));
    assert!(!row.offers("Step down"));
    let account = amira.open("/account").await;
    account.shows("You are the only Owner");
    assert!(!account.offers("Leave Organisation"));

    // With another Owner, they can go.
    manage(&mut amira, ADA, "Make Owner", &[]).await;
    let account = amira.open("/account").await;
    let left = amira.submit(&account, "Leave Organisation", &fields).await;
    left.shows("You have left.");
    assert_eq!(own_role(&mut ada).await, "Owner");
}

#[tokio::test]
async fn of_two_owners_who_act_at_once_one_stays() {
    let account = "/account";
    let members = "/members";
    let leave = (account, "", "Leave Organisation", ("password", PASSWORD));
    let nothing = ("", "");
    let viewer = ("role", "viewer");
    for (amiras, ottos) in [
        (
            (members, AMIRA, "Step down to Admin", nothing),
            (members, OTTO, "Step down to Admin", nothing),
        ),
        (
            (members, OTTO, "Save Role", viewer),
            (members, AMIRA, "Save Role", viewer),
        ),
        (
            (members, OTTO, "Remove Member", nothing),
            (members, AMIRA, "Remove Member", nothing),
        ),
        (leave, leave),
        (leave, (members, AMIRA, "Remove Member", nothing)),
        (leave, (members, OTTO, "Step down to Admin", nothing)),
    ] {
        let server = TestServer::start().await;
        let (mut amira, _) = set_up(&server).await;
        let mut otto = join(&server, &mut amira, ("Otto", OTTO), "owner").await;
        let mut vera = join(&server, &mut amira, ("Vera", "vera@example.com"), "viewer").await;
        let mut acting = Vec::new();
        for (browser, (address, email, button, field)) in [(&mut amira, amiras), (&mut otto, ottos)]
        {
            let mut page = browser.open(address).await;
            if !email.is_empty() {
                page = row_of(&page, email);
            }
            acting.push((browser.clone(), page, button, field));
        }
        let acting = acting
            .into_iter()
            .map(|(mut browser, page, button, field)| {
                tokio::spawn(async move { browser.submit(&page, button, &[field]).await.status })
            });
        // Started together, and only then awaited.
        for done in acting.collect::<Vec<_>>() {
            let status = soon(done).await.unwrap();
            assert!([200, 403, 409].contains(&status), "{}: {status}", amiras.2);
        }
        let page = vera.open("/members").await;
        let owners = page.html.matches("<span class=\"badge\">Owner</span>");
        assert_eq!(owners.count(), 1, "{} and {}", amiras.2, ottos.2);
    }
}

#[tokio::test]
async fn an_invitation_names_who_made_it_also_when_they_have_left() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut ada = join(&server, &mut amira, ("Ada", ADA), "admin").await;
    invite(&mut ada, COLIN, "viewer").await;
    amira.open("/members").await.shows("Invited by Ada. ");
    let removed = manage(&mut amira, ADA, "Remove Member", &[]).await;
    removed.shows("Invited by Ada (former Member). ");
}
