//! What an Extension that holds many Organisations does with Users, Organisations, Invitations, 2FA and email, through
//! the core's functions (ADR 0017): `TestExtension` lets people sign up and create Organisations, join where they are
//! invited, and has a page on which an Operator finds them.

use std::time::Duration;

use serde_json::json;
use warder::{
    extension::{Change, CreateError, Owner},
    storage::Error,
};

use crate::{
    apart::{acme_and_globex_with, create_acme_and_globex, of},
    support::{
        authenticator::set_up_2fa,
        browser::{Browser, Page},
        extension::{FIRST_PLAN, TestExtension},
        mail::MailServer,
        people::{PASSWORD, sign_in},
        sdk::{Sdk, event_id},
        server::TestServer,
        soon,
    },
};

/// Asks for a link to sign up with `email`.
async fn ask(server: &TestServer, email: &str) -> Page {
    let mut visitor = Browser::new(server);
    let page = visitor.open("/sign-up").await;
    visitor
        .submit(&page, "Email me a link", &[("email", email)])
        .await
}

/// The address of the only link in `text`, without the server's origin.
fn address_in(server: &TestServer, text: &str) -> String {
    let link = text.lines().find(|line| line.starts_with("http")).unwrap();
    link.strip_prefix(server.origin()).unwrap().to_owned()
}

/// The plans that the Extension keeps in its own table, by the id of the Organisation.
async fn plans(extension: &TestExtension) -> Vec<(i64, String)> {
    let read = |reading: &warder::extension::Reading<'_>| {
        let mut query =
            reading.prepare("SELECT organisation_id, plan FROM test_accounts ORDER BY 1")?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok::<_, Error>(rows.collect::<Result<_, _>>()?)
    };
    extension.core().read(read).await.unwrap()
}

#[tokio::test]
async fn someone_signs_up_with_an_address_that_a_link_proved_and_is_signed_in_to_their_new_organisation()
 {
    let mut mail = MailServer::start();
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let asked = ask(&server, "Hana@Example.com ").await;
    asked.shows("We sent a link to hana@example.com.");
    let email = mail.next().await;
    assert_eq!(email.recipient, "hana@example.com");
    assert_eq!(email.subject, "Sign up for Warder");

    let mut hana = Browser::new(&server);
    let link = address_in(&server, &email.text);
    let form = hana.open(&link).await;
    form.shows("You sign in with hana@example.com.");
    let short = [
        ("name", "Hana"),
        ("password", "short"),
        ("organisation", "Initech"),
    ];
    let refused = hana.submit(&form, "Create Organisation", &short).await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Use at least 12 characters."));
    let unnamed = [
        ("name", "Hana"),
        ("password", PASSWORD),
        ("organisation", " "),
    ];
    let refused = hana.submit(&form, "Create Organisation", &unnamed).await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Enter a name."));
    // Neither created anything.
    let core = extension.core();
    let nobody = core.read(|reading| reading.user_with_email("hana@example.com"));
    assert_eq!(nobody.await.unwrap(), None);
    assert!(plans(&extension).await.is_empty());

    let fields = [
        ("name", "Hana Ito"),
        ("password", PASSWORD),
        ("organisation", "Initech"),
    ];
    let dashboard = hana.submit(&form, "Create Organisation", &fields).await;
    dashboard.shows("<h1>Dashboard</h1>");
    dashboard.shows("Initech");
    assert!(
        dashboard.address.starts_with("/o/"),
        "{}",
        dashboard.address
    );
    let found = core.read(|reading| reading.find_organisations("initech"));
    let initech = found.await.unwrap().remove(0);
    assert_eq!(dashboard.address, format!("/o/{}/", initech.public_id));
    assert_eq!(
        plans(&extension).await,
        [(initech.id, FIRST_PLAN.to_owned())]
    );
    hana.open("/account").await.shows("Hana Ito");
    // The link worked once.
    assert_eq!(Browser::new(&server).open(&link).await.status, 410);
    // She signs in with what she gave.
    sign_in(&server, "hana@example.com")
        .await
        .1
        .shows("Initech");

    // The Owners are welcomed, with a link into the Organisation.
    let welcome = mail.next().await;
    assert_eq!(
        (&*welcome.recipient, &*welcome.subject),
        ("hana@example.com", "Welcome to Initech")
    );
    let projects = address_in(&server, &welcome.text);
    assert_eq!(projects, format!("/o/{}/projects", initech.public_id));
    assert_eq!(hana.open(&projects).await.status, 200);
}

#[tokio::test]
async fn a_user_its_organisation_and_the_extensions_rows_are_created_in_one_transaction_or_not_at_all()
 {
    let extension = TestExtension::of_many();
    let _server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let new = core.new_user("Hana Ito", "hana@example.com", PASSWORD.to_owned());
    let new = new.await.unwrap();
    let create = move |change: &Change<'_>| {
        let user = change.create_user(new)?;
        let created = change.create_organisation("Initech", user.id)?;
        // The Organisation has its row already, so this fails, and takes all the rest with it.
        let sql =
            "INSERT INTO test_accounts (organisation_id, plan) VALUES (?1, 'trial'), (?1, 'trial')";
        change.execute(sql, [created.organisation_id])?;
        Ok::<_, CreateError>(())
    };
    assert!(matches!(
        core.write(create).await,
        Err(CreateError::Storage(_))
    ));
    let found = core.read(|reading| {
        let user = reading.user_with_email("hana@example.com")?;
        Ok::<_, Error>((user, reading.find_organisations("")?))
    });
    assert_eq!(found.await.unwrap(), (None, Vec::new()));
    assert!(plans(&extension).await.is_empty());

    // An address that has a User is refused, whatever its case.
    let owner = Owner::New {
        name: "Amira Khan".to_owned(),
        email: "amira@example.com".to_owned(),
        password: PASSWORD.to_owned(),
    };
    core.create_organisation("Acme", owner).await.unwrap();
    let new = core.new_user("Amira", "AMIRA@example.com", PASSWORD.to_owned());
    let new = new.await.unwrap();
    let taken = core.write(move |change| change.create_user(new).map(|it| it.id));
    assert!(matches!(taken.await, Err(CreateError::EmailTaken)));
}

#[tokio::test]
async fn an_address_that_has_a_user_is_told_to_sign_in_and_the_page_says_the_same() {
    let mut mail = MailServer::start();
    let (server, _, _) = acme_and_globex_with(Some(&mail)).await;
    let known = ask(&server, "amira@example.com").await;
    let unknown = ask(&server, "hana@example.com").await;
    let plain = |page: &Page, email: &str| {
        let token = page.field("form_token").attributes["value"].clone();
        page.html.replace(email, "someone").replace(&token, "")
    };
    assert_eq!(
        plain(&known, "amira@example.com"),
        plain(&unknown, "hana@example.com")
    );
    let (one, other) = (mail.next().await, mail.next().await);
    let (to_amira, to_hana) = match one.recipient.as_str() {
        "amira@example.com" => (one, other),
        _ => (other, one),
    };
    assert!(
        to_amira
            .text
            .contains("You have a sign-in with this address already.")
    );
    assert_eq!(address_in(&server, &to_amira.text), "/sign-in");
    assert!(address_in(&server, &to_hana.text).starts_with("/sign-up/"));
}

#[tokio::test]
async fn a_user_who_exists_creates_another_organisation() {
    let mut mail = MailServer::start();
    let (server, acme, _) = acme_and_globex_with(Some(&mail)).await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let welcome = amira.open("/welcome").await;
    let fields = [("name", "")];
    let refused = amira.submit(&welcome, "Create Organisation", &fields).await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Enter a name."));
    let fields = [("name", "Initech")];
    let dashboard = amira.submit(&welcome, "Create Organisation", &fields).await;
    dashboard.shows("<h1>Dashboard</h1>");
    dashboard.shows("Initech");
    assert_ne!(dashboard.address, of(&acme, "/"));
    let account = amira.open("/account").await;
    account.shows("Acme");
    account.shows("Initech");
    assert_eq!(mail.next().await.subject, "Welcome to Initech");
}

#[tokio::test]
async fn a_user_sees_their_open_invitations_and_joins_and_nobody_else_can_for_them() {
    let (server, acme, globex) = acme_and_globex_with(None).await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let members = bo.open(&of(&globex, "/members")).await;
    let fields = [("email", "amira@example.com"), ("role", "contributor")];
    bo.submit(&members, "Create Invitation", &fields).await;

    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let welcome = amira.open("/welcome").await;
    welcome.shows("Bo Lind invited you to Globex as Contributor.");
    // An Invitation of hers is none of Bo's, who is no Member of Acme either.
    let (action, fields) = welcome.form("Join Globex");
    let token = bo.open("/welcome").await.field("form_token").attributes["value"].clone();
    let mut sent_by_bo = fields.clone();
    sent_by_bo.insert("form_token".to_owned(), token);
    assert_eq!(bo.post(&action, &sent_by_bo).await.status, 403);
    assert!(
        !bo.open("/welcome")
            .await
            .html
            .contains("invited you to Globex")
    );

    let joined = amira.submit(&welcome, "Join Globex", &[]).await;
    assert_eq!(joined.address, of(&globex, "/"));
    let members = bo.open(&of(&globex, "/members")).await;
    members.shows("amira@example.com");
    // It worked once, and is no longer offered.
    assert_eq!(amira.post(&action, &fields).await.status, 410);
    assert!(!amira.open("/welcome").await.offers("Join Globex"));
    assert_eq!(amira.open(&of(&acme, "/")).await.status, 200);
}

#[tokio::test]
async fn an_operator_finds_organisations_and_users_with_their_owners_projects_and_counts() {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (acme, globex) = create_acme_and_globex(&extension).await;
    let amira = acme.user_id;
    extension.name_operators(move |member| member.user_id == amira);
    let (mut amira, dashboard) = sign_in(&server, "amira@example.com").await;
    let project = amira
        .submit(&dashboard, "Create Project", &[("name", "Checkout")])
        .await;
    let sdk = Sdk::new(&project);
    for number in 1..=3 {
        let event = json!({ "message": format!("It broke {number}") });
        sdk.capture(&event_id(number), &event).await;
    }
    let projects = amira.open(&of(&acme, "/projects")).await;
    amira
        .submit(&projects, "Create Project", &[("name", "Shop")])
        .await;
    let settings = amira.open(&of(&acme, "/projects/2/settings")).await;
    amira.submit(&settings, "Archive Project", &[]).await;

    for asked in ["ACM", &acme.organisation_id.to_string(), &acme.public_id] {
        let page = amira.open(&format!("/installation/people?q={asked}")).await;
        let found = page.html.split("<h2>Users</h2>").next().unwrap();
        assert!(found.contains("<h3>Acme</h3>"), "{asked}: {found}");
        assert!(!found.contains("Globex"), "{asked}");
        assert!(found.contains("Owners: amira@example.com</p>"), "{asked}");
        assert!(
            found.contains("1 Checkout (active): 3 Events this hour"),
            "{asked}"
        );
        assert!(
            found.contains("2 Shop (archived): 0 Events this hour"),
            "{asked}"
        );
    }
    let globex_id = globex.organisation_id.to_string();
    for asked in ["lind", "BO@example.com", &globex.user_id.to_string()] {
        let page = amira.open(&format!("/installation/people?q={asked}")).await;
        let users = page.html.split("<h2>Users</h2>").nth(1).unwrap();
        assert!(users.contains("<h3>Bo Lind</h3>"), "{asked}: {users}");
        assert!(
            users.contains("Organisations: Globex as Owner</p>"),
            "{asked}"
        );
        assert!(!users.contains("Amira"), "{asked}");
    }
    let page = amira
        .open(&format!("/installation/people?q={globex_id}"))
        .await;
    page.shows("<h3>Globex</h3>");
    // Text that a search would take as more than itself finds only itself.
    let page = amira.open("/installation/people?q=%25").await;
    assert!(!page.html.contains("<h3>"));
}

#[tokio::test]
async fn an_operator_sees_who_uses_2fa_and_turns_it_off_and_the_password_is_still_needed() {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (acme, _) = create_acme_and_globex(&extension).await;
    let amira = acme.user_id;
    extension.name_operators(move |member| member.user_id == amira);
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let (app, _) = set_up_2fa(&mut bo, &server).await;
    let turned_on_at = server.clock.now();
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let people = "/installation/people?q=bo@example.com";
    amira.open(people).await.shows(&format!(
        "Uses 2FA since {turned_on_at}, not signed in with it yet."
    ));

    server.clock.advance(Duration::from_secs(90));
    let mut again = Browser::new(&server);
    let page = again.open("/sign-in").await;
    let fields = [("email", "bo@example.com"), ("password", PASSWORD)];
    let code = again.submit(&page, "Sign in", &fields).await;
    let signed_in_at = server.clock.now();
    let code = again
        .submit(&code, "Sign in", &[("code", &*app.code(&server))])
        .await;
    code.shows("<h1>Dashboard</h1>");
    let found = amira.open(people).await;
    found.shows(&format!("last signed in with it at {signed_in_at}."));

    let off = amira
        .submit(&found, "Turn off 2FA of bo@example.com", &[])
        .await;
    off.shows("Does not use 2FA.");
    // Bo still signs in with his password, and only with it, and needs no code.
    let mut wrong = Browser::new(&server);
    let page = wrong.open("/sign-in").await;
    let fields = [
        ("email", "bo@example.com"),
        ("password", "a wrong password"),
    ];
    assert_eq!(wrong.submit(&page, "Sign in", &fields).await.status, 422);
    sign_in(&server, "bo@example.com")
        .await
        .1
        .shows("<h1>Dashboard</h1>");
    // Nobody but an Operator can.
    let (action, fields) = found.form("Turn off 2FA of bo@example.com");
    let token = bo.open("/account").await.field("form_token").attributes["value"].clone();
    let mut sent_by_bo = fields;
    sent_by_bo.insert("form_token".to_owned(), token);
    assert_eq!(bo.post(&action, &sent_by_bo).await.status, 403);
}

/// Has the User with the id `operator` turn off the 2FA of Bo, as a job of the Extension does with no request: if the core
/// finds them an Operator now. Returns whether it did.
async fn turn_off_for(extension: &TestExtension, asker: i64) -> Option<bool> {
    let turn_off = move |change: &Change<'_>| {
        let bo = change.user_with_email("bo@example.com")?.unwrap().id;
        let Some(operator) = change.operator(asker)? else {
            return Ok(None);
        };
        assert_eq!(operator.user_id(), asker);
        Ok::<_, Error>(Some(change.turn_off_two_factor(bo, &operator)?))
    };
    extension.core().write(turn_off).await.unwrap()
}

#[tokio::test]
async fn a_job_turns_off_2fa_for_an_operator_whom_it_kept_and_who_is_one_still_also_after_a_restart()
 {
    let extension = TestExtension::of_many_whose_operators_use_2fa();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (acme, _) = create_acme_and_globex(&extension).await;
    let amira = acme.user_id;
    extension.name_operators(move |member| member.user_id == amira);
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    set_up_2fa(&mut bo, &server).await;
    let bo_id = {
        let find =
            |reading: &warder::extension::Reading<'_>| reading.user_with_email("bo@example.com");
        extension.core().read(find).await.unwrap().unwrap().id
    };

    // Only those who are Operators now, as at a request: Amira has no 2FA, and Bo is none.
    assert_eq!(turn_off_for(&extension, amira).await, None);
    assert_eq!(turn_off_for(&extension, bo_id).await, None);
    let (mut amira_browser, _) = sign_in(&server, "amira@example.com").await;
    set_up_2fa(&mut amira_browser, &server).await;

    let server = server.stop().await.start().await;
    assert_eq!(turn_off_for(&extension, amira).await, Some(true));
    assert_eq!(turn_off_for(&extension, amira).await, Some(false));
    // Bo still signs in with his password, and needs no code.
    sign_in(&server, "bo@example.com")
        .await
        .1
        .shows("<h1>Dashboard</h1>");
    // Once Amira is no Operator, nothing can act for her.
    extension.name_operators(|_| false);
    assert_eq!(turn_off_for(&extension, amira).await, None);
}

#[tokio::test]
async fn a_mail_server_that_hangs_holds_up_none_of_its_pages() {
    let mut mail = MailServer::start();
    let (server, acme, _) = acme_and_globex_with(Some(&mail)).await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    mail.hang("CONNECT");
    // Time stands still, so all of this is done while the mail server is waited for.
    ask(&server, "hana@example.com")
        .await
        .shows("Check your email");
    let started_at = server.clock.now();
    let gives_up_at = soon(server.clock.next_deadline()).await;
    assert_eq!(gives_up_at, started_at + Duration::from_secs(10));
    ask(&server, "amira@example.com")
        .await
        .shows("Check your email");
    let welcome = amira.open("/welcome").await;
    amira
        .submit(&welcome, "Create Organisation", &[("name", "Initech")])
        .await
        .shows("<h1>Dashboard</h1>");
    amira.open(&of(&acme, "/")).await.shows("Acme");
    assert!(mail.is_empty());

    // The next one has its turn after 10 seconds.
    mail.recover();
    server.clock.advance(Duration::from_secs(10));
    assert_eq!(mail.next().await.recipient, "amira@example.com");
    assert_eq!(mail.next().await.subject, "Welcome to Initech");
}
