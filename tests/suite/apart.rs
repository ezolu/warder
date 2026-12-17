//! Where there are many Organisations, none can delete or weaken a User's sign-in for the others, nor crowd out their data
//! or Notifications (ADRs 0014, 0017 and 0024).

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::Duration,
};

use rusqlite::Connection;
use serde_json::json;
use tokio::task::JoinHandle;
use warder::extension::Created;

use crate::{
    alerting::issues,
    organisations::new_owner,
    roles::route_of,
    support::{
        authenticator::set_up_2fa,
        browser::{Browser, Page, tags},
        extension::TestExtension,
        internet::{Internet, Receiver},
        mail::MailServer,
        people::{PASSWORD, accept, row_of, shown_link, sign_in},
        sdk::{Answer, Sdk, envelope, event_id, log, open_until_it_shows},
        server::TestServer,
        soon,
    },
};

/// A server that holds many Organisations: Acme, whose Owner is Amira, and Globex, whose Owner is Bo.
pub(crate) async fn acme_and_globex() -> (TestServer, Created, Created) {
    acme_and_globex_with(None).await
}

/// The same, with `mail` to send email through, if there is one.
pub(crate) async fn acme_and_globex_with(
    mail: Option<&MailServer>,
) -> (TestServer, Created, Created) {
    let extension = TestExtension::of_many();
    let server = match mail {
        Some(mail) => TestServer::start_with_mail_and_extension(mail, extension.clone()).await,
        None => TestServer::start_with_extension(extension.clone()).await,
    };
    let (acme, globex) = create_acme_and_globex(&extension).await;
    (server, acme, globex)
}

/// Creates Acme, whose Owner is Amira, and Globex, whose Owner is Bo, through `extension` of a server that runs.
pub(crate) async fn create_acme_and_globex(extension: &TestExtension) -> (Created, Created) {
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let owner = new_owner("Bo Lind", "bo@example.com");
    let globex = core.create_organisation("Globex", owner).await.unwrap();
    (acme, globex)
}

/// The address of `address` in the Organisation `created`.
pub(crate) fn of(created: &Created, address: &str) -> String {
    format!("/o/{}{address}", created.public_id)
}

/// Has `inviter`, an Owner or Admin of `organisation`, invite `email` with `role` on a server without email, and returns
/// the address of the link.
async fn invite(
    server: &TestServer,
    inviter: &mut Browser,
    organisation: &Created,
    email: &str,
    role: &str,
) -> String {
    let members = inviter.open(&of(organisation, "/members")).await;
    let fields = [("email", email), ("role", role)];
    let invited = inviter.submit(&members, "Create Invitation", &fields).await;
    shown_link(server, &invited)
}

/// Presses `button` in the row of `email` on the list of Members of `organisation`.
async fn manage(browser: &mut Browser, organisation: &Created, email: &str, button: &str) -> Page {
    let members = browser.open(&of(organisation, "/members")).await;
    browser.submit(&row_of(&members, email), button, &[]).await
}

/// The row of `organisation` in the table of the User's Organisations on their Account.
#[track_caller]
fn organisation_row(account: &Page, organisation: &str) -> String {
    let (_, section) = account.html.split_once("id=\"organisations\"").unwrap();
    let section = section.split("</section>").next().unwrap();
    let rows = section.split("<tr>").skip(2);
    let mut rows = rows.filter(|row| row.contains(&format!(">{organisation}</a>")));
    let row = rows.next();
    let row = row.unwrap_or_else(|| panic!("no {organisation} in {section}"));
    row.split("</tr>").next().unwrap().to_owned()
}

#[tokio::test]
async fn a_member_who_is_removed_or_leaves_keeps_their_user_and_is_sent_where_the_extension_says() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let link = invite(&server, &mut amira, &acme, "cai@example.com", "viewer").await;
    let (mut cai, dashboard) = accept(&server, &link, "Cai Wu").await;
    assert_eq!(dashboard.address, of(&acme, "/"));

    let members = manage(&mut amira, &acme, "cai@example.com", "Remove Member").await;
    members.shows("Their sign-in and their other Organisations stay.");
    assert!(!members.html.contains("cai@example.com"));
    // Cai is still signed in, in no Organisation, and goes where the Extension says.
    assert_eq!(cai.open(&of(&acme, "/")).await.status, 404);
    let welcome = cai.open("/").await;
    assert_eq!(welcome.address, "/welcome");
    welcome.shows("Hello, Cai Wu.");
    let account = cai.open("/account").await;
    account.shows("You are in no Organisation.");
    let (mut cai, welcome) = sign_in(&server, "cai@example.com").await;
    assert_eq!(welcome.address, "/welcome");

    // Another Organisation invites the same User, who leaves it again.
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let link = invite(&server, &mut bo, &globex, "cai@example.com", "admin").await;
    let invitation = cai.open(&link).await;
    let joined = cai.submit(&invitation, "Join Globex", &[]).await;
    assert_eq!(joined.address, of(&globex, "/"));
    let account = cai.open("/account").await;
    let row = organisation_row(&account, "Globex");
    assert!(row.contains("<td>Admin</td>"), "{row}");
    let fields = [("password", "not the password")];
    let refused = cai.submit(&account, "Leave Globex now", &fields).await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("This password is wrong."));
    // The form stays open in its row.
    let row = organisation_row(&refused, "Globex");
    assert!(row.contains("<details class=\"inline\" open>"), "{row}");
    let fields = [("password", PASSWORD)];
    let left = cai.submit(&refused, "Leave Globex now", &fields).await;
    assert_eq!(left.address, "/account?changed=left");
    left.shows("You have left the Organisation.");
    left.shows("You are in no Organisation.");
    assert_eq!(cai.open("/").await.address, "/welcome");
    let members = bo.open(&of(&globex, "/members")).await;
    assert!(!members.html.contains("cai@example.com"));
}

#[tokio::test]
async fn an_invitation_to_someone_with_a_user_adds_them_once_they_sign_in() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let link = invite(
        &server,
        &mut bo,
        &globex,
        "amira@example.com",
        "contributor",
    )
    .await;

    // Signed out, she is asked to sign in, and nothing about a new User.
    let mut amira = Browser::new(&server);
    let invitation = amira.open(&link).await;
    invitation.shows("amira@example.com has a sign-in here already.");
    assert!(!invitation.html.contains("type=\"password\""));
    let sign_in_page = amira
        .open(&invitation.link("Sign in as amira@example.com").unwrap())
        .await;
    let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
    let back = amira.submit(&sign_in_page, "Sign in", &fields).await;
    assert_eq!(back.address, link);
    // Someone else who is signed in cannot join for her.
    let (mut cai, _) = {
        let (mut amira_too, _) = sign_in(&server, "amira@example.com").await;
        let link = invite(&server, &mut amira_too, &acme, "cai@example.com", "viewer").await;
        accept(&server, &link, "Cai Wu").await
    };
    let wrong = cai.open(&link).await;
    wrong.shows(
        "This Invitation is for amira@example.com, and you are signed in as cai@example.com.",
    );
    assert!(!wrong.offers("Join Globex"));
    let token = wrong.field("form_token").attributes["value"].clone();
    let fields = [("form_token".to_owned(), token)].into_iter().collect();
    cai.post(&link, &fields).await;
    let members = bo.open(&of(&globex, "/members")).await;
    assert!(!members.html.contains("cai@example.com"));
    // They are asked to switch: that signs them out, and leads back to the Invitation once Amira has signed in.
    let switching = cai.submit(&wrong, "Switch to amira@example.com", &[]).await;
    assert!(
        switching.address.starts_with("/sign-in?"),
        "{}",
        switching.address
    );
    let signed_out = cai.open("/welcome").await;
    assert!(signed_out.address.starts_with("/sign-in?"));
    let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
    let switched = cai.submit(&switching, "Sign in", &fields).await;
    assert_eq!(switched.address, link);
    assert!(switched.offers("Join Globex"));

    let joined = amira.submit(&back, "Join Globex", &[]).await;
    assert_eq!(joined.address, of(&globex, "/"));
    let members = bo.open(&of(&globex, "/members")).await;
    let row = row_of(&members, "amira@example.com");
    row.shows("Contributor");
    assert_eq!(amira.open(&link).await.status, 410);
    // She is in both, with her Role in each, and may leave the one where she is not the only Owner.
    let account = amira.open("/account").await;
    let acme_row = organisation_row(&account, "Acme");
    assert!(acme_row.contains("<td>Owner</td>"), "{acme_row}");
    assert!(
        acme_row.contains("The only Owner, so you cannot leave"),
        "{acme_row}"
    );
    let globex_row = organisation_row(&account, "Globex");
    assert!(globex_row.contains("<td>Contributor</td>"), "{globex_row}");
    assert!(globex_row.contains("Leave Globex now"), "{globex_row}");
}

#[tokio::test]
async fn each_organisation_has_its_own_choice_of_notification_emails() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let link = invite(&server, &mut bo, &globex, "amira@example.com", "viewer").await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let invitation = amira.open(&link).await;
    amira.submit(&invitation, "Join Globex", &[]).await;

    let account = amira.open("/account").await;
    let (action, fields) = account.form("Save choice for Globex");
    assert_eq!(action, of(&globex, "/account/notifications"));
    assert_eq!(fields.get("emails").map(String::as_str), Some("on"));
    let mut off = fields;
    off.remove("emails");
    let saved = amira.post(&action, &off).await;
    saved.shows("You no longer get the Notifications of Globex by email.");
    assert!(
        !saved
            .form("Save choice for Globex")
            .1
            .contains_key("emails")
    );
    assert!(saved.form("Save choice for Acme").1.contains_key("emails"));
    let fields = [("emails", "on")];
    let again = amira
        .submit(&saved, "Save choice for Globex", &fields)
        .await;
    again.shows("You get the Notifications of Globex by email again.");
    assert_eq!(
        account.form("Save choice for Acme").0,
        of(&acme, "/account/notifications")
    );
}

#[tokio::test]
async fn nobody_turns_off_the_2fa_of_a_user_who_belongs_to_another_organisation_too() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let link = invite(&server, &mut bo, &globex, "amira@example.com", "viewer").await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let invitation = amira.open(&link).await;
    amira.submit(&invitation, "Join Globex", &[]).await;
    set_up_2fa(&mut amira, &server).await;
    // Dee belongs to Globex alone.
    let link = invite(&server, &mut bo, &globex, "dee@example.com", "viewer").await;
    let (mut dee, _) = accept(&server, &link, "Dee Ray").await;
    set_up_2fa(&mut dee, &server).await;

    let members = bo.open(&of(&globex, "/members")).await;
    let amiras = row_of(&members, "amira@example.com");
    amiras.shows("2FA on");
    assert!(!amiras.offers("Turn off 2FA"));
    // Nor does sending the form do it.
    let (remove, _) = amiras.form("Remove Member");
    let turn_off = remove.replace("/remove", "/2fa/off");
    let token = members.field("form_token").attributes["value"].clone();
    let fields = [("form_token".to_owned(), token)].into_iter().collect();
    let refused = bo.post(&turn_off, &fields).await;
    assert_eq!(refused.status, 409);
    assert!(
        refused
            .html
            .contains("<b>The 2FA of Amira Khan stays on.</b>")
    );
    assert!(
        row_of(&refused, "amira@example.com")
            .html
            .contains("2FA on")
    );
    let account = amira.open("/account").await;
    let section = account.section("Two-factor sign-in").unwrap();
    assert!(
        section.starts_with("2FA: a code from an authenticator app when you sign in. On since"),
        "{section}"
    );
    assert!(account.offers("Turn off 2FA"));

    let done = manage(&mut bo, &globex, "dee@example.com", "Turn off 2FA").await;
    done.shows("Dee Ray now signs in with only their password.");
    // In her own Organisation, Amira is the only one, so nobody else could.
    let members = amira.open(&of(&acme, "/members")).await;
    assert!(!members.offers("Turn off 2FA"));
}

#[tokio::test]
async fn an_organisation_that_requires_2fa_waits_for_it_and_the_others_stay_open() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let link = invite(&server, &mut bo, &globex, "amira@example.com", "viewer").await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let invitation = amira.open(&link).await;
    amira.submit(&invitation, "Join Globex", &[]).await;
    set_up_2fa(&mut bo, &server).await;
    let settings = bo.open(&of(&globex, "/organisation/settings")).await;
    bo.submit(&settings, "Require 2FA", &[]).await;

    let address = of(&globex, "/projects");
    let waits = amira.open(&address).await;
    let next = format!("%2Fo%2F{}%2Fprojects", globex.public_id);
    assert_eq!(waits.address, format!("/account/2fa?next={next}"));
    waits.shows("Globex requires 2FA.</b> Set it up to open its pages.");
    assert!(!waits.offers("Sign out"));
    assert!(waits.link("Cancel").is_some());
    // Her own Organisation and her Account stay open.
    let projects = amira.open(&of(&acme, "/projects")).await;
    assert_eq!(projects.address, of(&acme, "/projects"));
    assert_eq!(amira.open("/account").await.status, 200);
    // So does Globex once she has set it up.
    set_up_2fa(&mut amira, &server).await;
    let projects = amira.open(&address).await;
    assert_eq!((projects.status, projects.address), (200, address));
}

#[tokio::test]
async fn recovery_from_the_server_restores_a_sign_in_and_never_grants_a_role() {
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    // Nobody is an Owner of Acme any more, as if the database said so.
    let server = server.stop().await.with_role("admin").await.start().await;

    let data_dir = server.data_dir().to_str().unwrap().to_owned();
    let arguments = [
        "warder",
        "recover",
        "amira@example.com",
        "--data-dir",
        &data_dir,
    ];
    let printed = warder::cli::run_command_with(extension.clone(), arguments).await;
    let printed = printed.unwrap();
    let link = printed.lines().last().unwrap();
    let link = link.strip_prefix(server.origin()).unwrap();
    let mut amira = Browser::new(&server);
    let page = amira.open(link).await;
    let fields = [("password", "a new password for her")];
    let dashboard = amira.submit(&page, "Set password", &fields).await;
    assert_eq!(dashboard.address, of(&acme, "/"));
    dashboard.shows("<span>Admin</span>");
    let account = amira.open("/account").await;
    let row = organisation_row(&account, "Acme");
    assert!(row.contains("<td>Admin</td>"), "{row}");
    let members = amira.open(&of(&acme, "/members")).await;
    assert!(!members.html.contains("<span class=\"badge\">Owner</span>"));
}

/// Creates a Project called `name` in `organisation`, and returns its SDK.
pub(crate) async fn sdk_in(browser: &mut Browser, organisation: &Created, name: &str) -> Sdk {
    let projects = browser.open(&of(organisation, "/projects")).await;
    let settings = browser
        .submit(&projects, "Create Project", &[("name", name)])
        .await;
    assert_eq!(settings.status, 200);
    Sdk::new(&settings)
}

/// An envelope with an Event of nearly 1 MB, which is the most it may have.
fn large(number: usize) -> String {
    let event = json!({ "message": "It broke", "extra": "a".repeat(1024 * 1024 - 100) });
    envelope(&event_id(number), &event)
}

/// Returns once `is_so`, which the test cannot wait for in another way.
async fn until(is_so: impl Fn() -> bool) {
    let wait = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(wait).await;
}

/// How many requests wait for room, which they do for a second.
fn waiting(server: &TestServer) -> usize {
    let until = server.clock.now() + Duration::from_secs(1);
    server
        .clock
        .deadlines()
        .iter()
        .filter(|it| **it == until)
        .count()
}

/// How many Projects of Acme flood the Backlog. Were each Project to share it with all others, as where there is one
/// Organisation, they would leave Globex less than an Event.
const FLOODING: usize = 8;

#[tokio::test]
async fn an_organisation_that_floods_through_many_projects_costs_the_others_nothing() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let mut flooding = Vec::new();
    for number in 0..FLOODING {
        flooding.push(sdk_in(&mut amira, &acme, &format!("Flood {number}")).await);
    }
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let quiet = sdk_in(&mut bo, &globex, "Quiet").await;
    // Nothing leaves the Backlog, so what Acme sends fills it.
    server.break_disk();
    let mut taken = 0;
    let mut by_project = Vec::new();
    let mut refused: Vec<JoinHandle<Answer>> = Vec::new();
    for sdk in &flooding {
        let before = taken;
        refused.push(loop {
            let sdk_of_one = sdk.clone();
            let number = taken;
            let mut sent = tokio::spawn(async move { sdk_of_one.send(large(number)).await });
            tokio::select! {
                answer = &mut sent => assert_eq!(answer.unwrap().status, 200),
                () = until(|| waiting(&server) == refused.len() + 1) => break sent,
            }
            taken += 1;
            assert!(taken <= 140, "there is no end to it");
        });
        by_project.push(taken - before);
    }
    // About half of the 256 MB, however many Projects it has.
    assert!((120..=136).contains(&taken), "{taken}");
    for number in 0..20 {
        let sent = soon(quiet.send(large(number))).await;
        assert_eq!(sent.status, 200, "{number}");
    }
    server.clock.advance(Duration::from_secs(1));
    for refused in refused {
        assert_eq!(soon(refused).await.unwrap().status, 429);
    }

    // Globex's are processed in its turns, long before all of Acme's: here, before the first 100 Events are stored.
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let stop = "CREATE TRIGGER stop BEFORE INSERT ON events
        WHEN (SELECT count(*) FROM events) >= 100
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(stop).unwrap();
    server.mend_disk();
    server.clock.advance(Duration::from_secs(10));
    let issues = of(&globex, "/projects/9/issues");
    let shown = open_until_it_shows(&mut bo, &issues, "20 Events").await;
    assert!(!shown.html.contains("Refused in the last"));
    // Then Acme's, all that was taken.
    main.execute_batch("DROP TRIGGER stop").unwrap();
    for (project, taken) in (1..).zip(by_project) {
        server.clock.advance(Duration::from_secs(1));
        let issues = of(&acme, &format!("/projects/{project}/issues"));
        let events = match taken {
            1 => "1 Event".to_owned(),
            taken => format!("{taken} Events"),
        };
        open_until_it_shows(&mut amira, &issues, &events).await;
    }
}

/// How many Projects of Acme have Channels whose receivers hang, each with two: together more than can be sent to at once.
const HANGING: i64 = 8;

/// Adds a webhook Channel called `name` to the Project with the id `project` of `organisation`, which sends to a receiver
/// at `host`, and returns that.
async fn add_channel(
    browser: &mut Browser,
    internet: &Internet,
    (organisation, project): (&Created, i64),
    (name, host, address): (&str, &str, &str),
) -> Receiver {
    let receiver = internet.receiver(host, address).await;
    let page = of(organisation, &format!("/projects/{project}/notifications"));
    let page = browser.open(&page).await;
    let address = format!("https://{host}/in");
    let fields = [("name", name), ("address", &address)];
    let added = browser.submit(&page, "Add webhook Channel", &fields).await;
    added.shows("The Channel was added.");
    receiver
}

/// Adds an Alert rule for every new Issue of the Project with the id `project`, to all of its Channels.
async fn add_rule(browser: &mut Browser, organisation: &Created, project: i64) {
    let page = of(organisation, &format!("/projects/{project}/notifications"));
    let page = browser.open(&page).await;
    let boxes = page.html.split("name=\"channel-").skip(1);
    let boxes: Vec<String> = boxes
        .map(|rest| format!("channel-{}", rest.split('"').next().unwrap()))
        .collect();
    let mut fields: Vec<(&str, &str)> = boxes.iter().map(|it| (it.as_str(), "on")).collect();
    fields.push(("name", "Everything"));
    let added = browser.submit(&page, "Save new Alert rule", &fields).await;
    added.shows("The Alert rule was saved.");
}

/// Waits until each of the `channels` of the Project with the id `project` has a Notification waiting.
async fn until_gathered(
    browser: &mut Browser,
    organisation: &Created,
    project: i64,
    channels: usize,
) {
    let page = of(organisation, &format!("/projects/{project}/notifications"));
    let gathered = async {
        loop {
            let html = browser.open(&page).await.html;
            if html.matches("1 Notification with 1 Issue waits.").count() == channels {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(gathered).await;
}

#[tokio::test]
async fn while_one_organisations_receivers_hang_it_holds_at_most_half_of_the_places() {
    let internet = Internet::new();
    let outbound = internet.outbound("", false);
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_outbound_and_extension(outbound, extension.clone()).await;
    let core = extension.core();
    let owner = new_owner("Amira Khan", "amira@example.com");
    let acme = core.create_organisation("Acme", owner).await.unwrap();
    let owner = new_owner("Bo Lind", "bo@example.com");
    let globex = core.create_organisation("Globex", owner).await.unwrap();
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;

    // Acme has Projects whose receivers all hang. Were the places shared among Projects alone, as where there is one
    // Organisation, they would hold all 16.
    let mut hanging = Vec::new();
    let mut acmes = Vec::new();
    for project in 1..=HANGING {
        acmes.push(sdk_in(&mut amira, &acme, &format!("Shop {project}")).await);
        for number in 0..2 {
            let host = format!("hook-{project}-{number}.example.com");
            let address = format!("93.184.21{project}.{}", number + 10);
            let channel = (format!("Hook {number}"), host, address);
            let receiver = add_channel(
                &mut amira,
                &internet,
                (&acme, project),
                (&channel.0, &channel.1, &channel.2),
            )
            .await;
            receiver.reply("");
            hanging.push(receiver);
        }
        add_rule(&mut amira, &acme, project).await;
    }
    let billing = sdk_in(&mut bo, &globex, "Billing").await;
    let channel = ("Billing", "healthy.example.com", "93.184.216.1");
    let globexs = HANGING + 1;
    let mut healthy = add_channel(&mut bo, &internet, (&globex, globexs), channel).await;
    add_rule(&mut bo, &globex, globexs).await;

    for (number, sdk) in acmes.iter().enumerate() {
        let event = json!({ "message": "Acme is down" });
        sdk.capture(&event_id(number + 1), &event).await;
    }
    let event = json!({ "message": "Billing is down" });
    billing.capture(&event_id(100), &event).await;
    // Each waits for its minute to gather, from the same moment.
    for project in 1..=HANGING {
        until_gathered(&mut amira, &acme, project, 2).await;
    }
    until_gathered(&mut bo, &globex, globexs, 1).await;
    let due: jiff::Timestamp = "2030-01-01T00:01:00Z".parse().unwrap();
    assert_eq!(server.clock.deadlines(), [due]);
    server.clock.advance(Duration::from_secs(60));

    // Globex's comes at once, while 8 of Acme's hang.
    let notified = healthy.next().await.json();
    assert_eq!(issues(&notified)[0].0, "Billing is down");
    let reached = || hanging.iter().filter(|it| !it.is_empty()).count();
    until(|| reached() >= 8).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(reached(), 8);
    // Once their time is up, the other 8 get theirs.
    server.clock.advance(Duration::from_secs(10));
    until(|| hanging.iter().all(|it| !it.is_empty())).await;
}

#[tokio::test]
async fn one_organisation_watches_at_most_half_of_the_streams_of_logs() {
    let (server, acme, globex) = acme_and_globex().await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    let page = amira.open(&of(&acme, "/logs?view=stream")).await;
    let address = page.live().unwrap();
    let mut acmes = Vec::new();
    for _ in 0..25 {
        acmes.push(amira.watch(&page).await);
    }
    assert_eq!(amira.request_live(&address).await.status(), 503);
    let page = bo.open(&of(&globex, "/logs?view=stream")).await;
    let mut globexs = Vec::new();
    // Half of what is left, as a Project of one Organisation has.
    for _ in 0..13 {
        globexs.push(bo.watch(&page).await);
    }
    let address = page.live().unwrap();
    assert_eq!(bo.request_live(&address).await.status(), 503);
    drop((acmes, globexs));
}

/// What only Acme has, which no page may show to anyone else.
const ACME_ONLY: [&str; 8] = [
    "Acme",
    "Amira",
    "Storefront",
    "It broke at Acme",
    "The card of Acme was declined",
    "acme-backup",
    "Acme on call",
    "acme-cards",
];

/// One form on a page: where it is sent, and what it sends.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Form {
    pub action: String,
    pub fields: BTreeMap<String, String>,
}

/// Every form on `page` that is sent to an address that starts with `start`, once for each button with a name.
fn forms_on(page: &Page, start: &str) -> Vec<Form> {
    let mut found = Vec::new();
    for rest in page.html.split("<form").skip(1) {
        let form = rest.split("</form>").next().unwrap();
        let all = tags(&format!("<form{form}"));
        let Some(action) = all[0]
            .attributes
            .get("action")
            .filter(|it| it.starts_with(start))
        else {
            continue;
        };
        let mut fields = BTreeMap::new();
        let mut named = Vec::new();
        for tag in &all[1..] {
            let attributes = &tag.attributes;
            let Some(name) = attributes.get("name") else {
                continue;
            };
            let value = attributes.get("value").cloned().unwrap_or_default();
            match (
                tag.name.as_str(),
                attributes.get("type").map(String::as_str),
            ) {
                ("button", _) => named.push((name.clone(), value)),
                ("input", Some("checkbox" | "radio")) if !attributes.contains_key("checked") => {}
                ("input", _) => {
                    fields.entry(name.clone()).or_insert(value);
                }
                ("select", _) => {
                    let options = form.split(&format!("name=\"{name}\"")).nth(1).unwrap();
                    let option = tags(options).into_iter().find(|it| it.name == "option");
                    let value = option.and_then(|it| it.attributes.get("value").cloned());
                    fields.insert(name.clone(), value.unwrap_or_default());
                }
                _ => {}
            }
        }
        let action = action.clone();
        if named.is_empty() {
            found.push(Form {
                action: action.clone(),
                fields: fields.clone(),
            });
        }
        for (name, value) in named {
            let mut fields = fields.clone();
            fields.insert(name, value);
            found.push(Form {
                action: action.clone(),
                fields,
            });
        }
    }
    found
}

/// Every page of Acme that Amira, its Owner, reaches from its Dashboard, one address for each route, and every form on
/// them that is sent to an address of Acme.
async fn crawl(
    server: &TestServer,
    amira: &mut Browser,
    acme: &str,
    also: &[String],
) -> (BTreeMap<String, Page>, BTreeSet<Form>) {
    let routes = server.routes();
    let mut pages = BTreeMap::new();
    let mut forms = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut seen_forms = BTreeSet::new();
    let mut next: VecDeque<String> = also.iter().cloned().collect();
    next.push_front(format!("{acme}/"));
    while let Some(address) = next.pop_front() {
        let path = address.strip_prefix(acme).unwrap();
        let route = route_of(routes, "GET", path);
        // Each Project has forms of its own, as it may be archived.
        let project = path
            .strip_prefix("/projects/")
            .and_then(|it| it.split(['/', '?']).next());
        let is_new = seen.insert((route.to_owned(), project.map(str::to_owned)));
        if pages.contains_key(&address) || !is_new && !also.contains(&address) {
            continue;
        }
        let page = amira.open(&address).await;
        assert_eq!(
            (page.status, &page.address),
            (200, &address),
            "{}",
            page.html
        );
        for tag in page.tags() {
            let href = tag.attributes.get("href").filter(|_| tag.name == "a");
            if let Some(href) = href.filter(|it| it.starts_with(&format!("{acme}/"))) {
                next.push_back(href.split('#').next().unwrap().to_owned());
            }
        }
        for form in forms_on(&page, &format!("{acme}/")) {
            let path = form.action.strip_prefix(acme).unwrap();
            let route = route_of(routes, "POST", path);
            let button = form
                .fields
                .iter()
                .find(|(name, _)| ["action", "state", "role"].contains(&name.as_str()));
            if seen_forms.insert((route.to_owned(), button.map(|it| it.1.clone()))) {
                forms.insert(form);
            }
        }
        pages.insert(address, page);
    }
    (pages, forms)
}

/// Acme, filled with something of every kind, and Globex beside it, on a server with `mail`.
pub(crate) struct FilledAcme {
    pub server: TestServer,
    pub extension: Arc<TestExtension>,
    pub mail: MailServer,
    pub acme: Created,
    pub globex: Created,
    /// Acme's Owner.
    pub amira: Browser,
    /// A Viewer of Acme, who uses 2FA.
    pub cai: Browser,
    /// Globex's Owner.
    pub bo: Browser,
    /// Every page of Acme that Amira reaches from its Dashboard, one address for each route, as she saw it.
    pub pages: BTreeMap<String, Page>,
    /// Every form on them that is sent to an address of Acme, and those about a place in Acme on Amira's and Cai's
    /// Account.
    pub forms: BTreeSet<Form>,
}

/// Fills Acme with something of every kind, as [`FilledAcme`] has it.
pub(crate) async fn filled_acme() -> FilledAcme {
    let mut mail = MailServer::start();
    let extension = TestExtension::of_many();
    let server = TestServer::start_with_mail_and_extension(&mail, extension.clone()).await;
    let (acme, globex) = create_acme_and_globex(&extension).await;
    let (mut amira, _) = sign_in(&server, "amira@example.com").await;
    let shop = sdk_in(&mut amira, &acme, "Storefront").await;
    let event = json!({ "message": "It broke at Acme", "release": "1.0.0" });
    shop.capture(&event_id(1), &event).await;
    shop.log(&[log(0.0, "The card of Acme was declined")]).await;
    let schedule = json!({ "schedule": { "type": "crontab", "value": "@daily" } });
    let check_in =
        json!({ "monitor_slug": "acme-backup", "status": "ok", "monitor_config": schedule });
    shop.check_in(&check_in).await;
    open_until_it_shows(
        &mut amira,
        &of(&acme, "/projects/1/cron-monitors"),
        "acme-backup",
    )
    .await;
    open_until_it_shows(
        &mut amira,
        &of(&acme, "/projects/1/logs"),
        "The card of Acme",
    )
    .await;
    let issue = open_until_it_shows(
        &mut amira,
        &of(&acme, "/projects/1/issues/1"),
        "It broke at Acme",
    )
    .await;
    amira
        .submit(&issue, "Add Label", &[("name", "acme-cards")])
        .await;
    let logs = amira.open(&of(&acme, "/logs?q=card")).await;
    amira
        .submit(&logs, "Save search", &[("name", "acme-cards")])
        .await;
    let page = amira.open(&of(&acme, "/projects/1/notifications")).await;
    let fields = [
        ("name", "Acme on call"),
        ("address", "https://example.com/"),
    ];
    let added = amira.submit(&page, "Add webhook Channel", &fields).await;
    // An address that waits until it confirms, which can be asked again.
    let fields = [
        ("name", "Acme agency"),
        ("to", "address"),
        ("email", "alerts@example.net"),
    ];
    let asked = amira.submit(&added, "Add email Channel", &fields).await;
    asked.shows("The address was asked to confirm.");
    mail.next().await;
    add_rule(&mut amira, &acme, 1).await;
    let mut links = Vec::new();
    for email in ["hana@example.com", "cai@example.com"] {
        let members = amira.open(&of(&acme, "/members")).await;
        let fields = [("email", email), ("role", "viewer")];
        let invited = amira.submit(&members, "Send Invitation", &fields).await;
        invited.shows("Invitation emailed to");
        let link = mail.next().await.link();
        links.push(link.strip_prefix(server.origin()).unwrap().to_owned());
    }
    let (mut cai, _) = accept(&server, &links[1], "Cai Wu").await;
    set_up_2fa(&mut cai, &server).await;
    let project_logs = amira.open(&of(&acme, "/projects/1/logs?q=card")).await;
    amira
        .submit(&project_logs, "Save search", &[("name", "acme-cards")])
        .await;
    // An Archived Project, and one pending deletion, have forms of their own.
    sdk_in(&mut amira, &acme, "Archived").await;
    let page = amira.open(&of(&acme, "/projects/2/settings")).await;
    amira.submit(&page, "Archive Project", &[]).await;
    sdk_in(&mut amira, &acme, "Deleted").await;
    let page = amira.open(&of(&acme, "/projects/3/settings")).await;
    let fields = [("name", "Deleted"), ("password", PASSWORD)];
    amira.submit(&page, "Delete Project", &fields).await;
    sdk_in(&mut amira, &acme, "Keyless").await;
    let page = amira.open(&of(&acme, "/projects/4/settings")).await;
    amira.submit(&page, "Revoke key", &[]).await;
    let (mut bo, _) = sign_in(&server, "bo@example.com").await;
    sdk_in(&mut bo, &globex, "Billing").await;

    let acme_path = of(&acme, "");
    let also = [
        of(&acme, "/projects?show=pending"),
        of(&acme, "/projects?show=archived"),
        of(&acme, "/projects/1/cron-monitors/new"),
        of(&acme, "/logs?q=card"),
        of(&acme, "/projects/1/logs?q=card"),
        of(&acme, "/logs?view=stream"),
        of(&acme, "/projects/1/logs?view=stream"),
        of(&acme, "/billing"),
        of(&acme, "/billing/1"),
    ];
    let (pages, mut forms) = crawl(&server, &mut amira, &acme_path, &also).await;
    // The Account is outside any Organisation, and has the forms about a place in Acme. Cai, who is not its only Owner,
    // may leave it.
    for browser in [&mut amira, &mut cai] {
        let account = browser.open("/account").await;
        forms.extend(forms_on(&account, &format!("{acme_path}/")));
    }
    FilledAcme {
        server,
        extension,
        mail,
        acme,
        globex,
        amira,
        cai,
        bo,
        pages,
        forms,
    }
}

#[tokio::test]
async fn a_member_of_another_organisation_opens_and_changes_nothing_of_one() {
    let FilledAcme {
        server,
        acme,
        globex,
        mut amira,
        mut bo,
        pages,
        forms,
        ..
    } = filled_acme().await;
    let acme_path = of(&acme, "");
    let streams: Vec<String> = pages.values().filter_map(Page::live).collect();
    assert_eq!(streams.len(), 2, "{streams:?}");
    let routes = server.routes();
    let mut tried = BTreeSet::new();

    let not_found = bo.open("/o/nothing/").await;
    let not_found = not_found.html.replace("\"/o/nothing/\"", "\"\"");
    let globex_path = of(&globex, "");
    for address in pages.keys() {
        let path = address.strip_prefix(&acme_path).unwrap();
        tried.insert(route_of(routes, "GET", path).to_owned());
        let page = bo.open(address).await;
        let escaped = address.replace('&', "&#38;");
        let html = page.html.replace(&format!("\"{escaped}\""), "\"\"");
        assert_eq!((page.status, html), (404, not_found.clone()), "{address}");
        // With Acme's ids in Bo's own Organisation.
        let page = bo.open(&format!("{globex_path}{path}")).await;
        for only in ACME_ONLY {
            assert!(!page.html.contains(only), "{only} on {path}: {}", page.html);
        }
    }
    for address in &streams {
        let path = address.strip_prefix(&acme_path).unwrap();
        tried.insert(route_of(routes, "GET", path).to_owned());
        assert_eq!(bo.request_live(address).await.status(), 404, "{address}");
        // Bo's own stream of all Projects is his, but Acme's Project is none of his.
        if path.starts_with("/projects/") {
            let swapped = bo.request_live(&format!("{globex_path}{path}")).await;
            assert_eq!(swapped.status(), 404, "{path}");
        }
    }
    let own = bo.open(&of(&globex, "/")).await;
    let token = own.field("form_token").attributes["value"].clone();
    for form in &forms {
        let path = form.action.strip_prefix(&acme_path).unwrap();
        let route = route_of(routes, "POST", path);
        tried.insert(route.to_owned());
        let mut fields = form.fields.clone();
        fields.insert("form_token".to_owned(), token.clone());
        let sent = bo.post(&form.action, &fields).await;
        assert_eq!(sent.status, 404, "{form:?}: {}", sent.html);
        // With Acme's ids in Bo's own Organisation, where he may do all else.
        if !route.contains('{') {
            continue;
        }
        // Some find nothing, and some do nothing to what is not there, as deleting what is gone.
        let sent = bo.post(&format!("{globex_path}{path}"), &fields).await;
        for only in ACME_ONLY {
            assert!(
                !sent.html.contains(only),
                "{only} after {path}: {}",
                sent.html
            );
        }
    }

    // Nothing of Acme changed.
    for (address, before) in &pages {
        let after = amira.open(address).await;
        assert_eq!(after.html, before.html, "{address}");
    }
    // Every route of an Organisation was tried. The others are outside any.
    let untried: Vec<_> = routes.iter().filter(|it| !tried.contains(*it)).collect();
    let unknown: Vec<_> = untried
        .iter()
        .filter(|it| !OUTSIDE.contains(&it.as_str()))
        .collect();
    assert!(unknown.is_empty(), "try {unknown:?}, or name it in OUTSIDE");
}

/// The routes outside any Organisation, which have no `/o/<id>` in front: the User's own, those for anyone, the Operator
/// area, and outside calls.
pub(crate) const OUTSIDE: [&str; 50] = [
    "GET /up",
    "GET /assets/{name}",
    "POST /organisation/notifications",
    "POST /organisation/retention",
    "POST /organisation/disk",
    "GET /organisation/self-health",
    "GET /account",
    "POST /account/name",
    "POST /account/password",
    "POST /account/email",
    "GET /account/email/{link}",
    "POST /account/email/{link}",
    "GET /account/2fa",
    "POST /account/2fa",
    "POST /account/2fa/codes",
    "POST /account/2fa/off",
    "ANY /api/{*address}",
    "GET /setup",
    "POST /setup",
    "GET /sign-in",
    "POST /sign-in",
    "GET /sign-in/code",
    "POST /sign-in/code",
    "GET /password",
    "POST /password",
    "GET /password/{link}",
    "POST /password/{link}",
    "GET /invitations/{link}",
    "POST /invitations/{link}",
    "GET /emails/confirm/{link}",
    "POST /emails/confirm/{link}",
    "GET /emails/stop/{link}",
    "POST /emails/stop/{link}",
    "POST /emails/allow/{link}",
    "POST /sign-out",
    "POST /theme",
    "GET /plans",
    "GET /welcome",
    "POST /welcome/organisations",
    "POST /welcome/invitations/{invitation}",
    "GET /sign-up",
    "POST /sign-up",
    "GET /sign-up/{token}",
    "POST /sign-up/{token}",
    "GET /installation/plans",
    "GET /installation/people",
    "POST /installation/people/{user}/two-factor",
    "POST /hooks/paid",
    "GET /client",
    "POST /hooks/client",
];
