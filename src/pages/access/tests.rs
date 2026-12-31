//! The check of Roles, on routes made for the test: Warder has too few yet to show every Role.

use std::{net::SocketAddr, sync::Arc};

use axum::http::StatusCode;
use rusqlite::Transaction;
use tokio::net::TcpListener;

use super::{Access, Routes};
use crate::{
    BackupSettings, ManualClock,
    backups::Backups,
    cron_monitors::CronMonitors,
    events::Issues,
    extension::NoExtension,
    health::{Health, Taken},
    ingest::{Extended, Ingest},
    keeping::{Keeping, SystemDisk},
    links::{BaseUrl, Links},
    logs::{Live, Logs},
    losses::Losses,
    mailer::{Configured, Mailer},
    notifications::Channels,
    outbound::Outbound,
    pages::{App, visit::Visit},
    people::{Member, People, Role, Setup, Token},
    projects::Projects,
    storage::{self, Storage},
};

const ADDRESSES: [(&str, Access); 6] = [
    ("/anyone", Access::Anyone),
    ("/signed-in", Access::BeforeTwoFactor),
    ("/viewer", Access::Member(Role::Viewer)),
    ("/contributor", Access::Member(Role::Contributor)),
    ("/admin", Access::Member(Role::Admin)),
    ("/owner", Access::Member(Role::Owner)),
];

async fn serve(app: App) -> SocketAddr {
    let mut routes = Routes::new(app);
    for (address, access) in ADDRESSES {
        routes = match access {
            // One address for any method, which is guarded in its own way.
            Access::Member(Role::Owner) => {
                routes.any(address, access, async |member: Member| member.role.name())
            }
            Access::Member(_) => {
                let handler = async |member: Member| member.role.name();
                routes
                    .get(address, access, handler)
                    .post(address, access, handler)
            }
            _ => {
                routes
                    .get(address, access, async || "open")
                    .post(address, access, async || "open")
            }
        };
    }
    let is_signed_in = async |visit: Visit| visit.session.is_some().to_string();
    routes = routes
        .post("/outside", Access::OutsideCall, is_signed_in)
        .post("/form", Access::Anyone, is_signed_in);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, routes.into_router()).into_future());
    address
}

/// The addresses that open with `token`, for a page and for a form alike.
async fn open_with(server: SocketAddr, token: &Token) -> Vec<&'static str> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let cookie = format!("warder_session={}", token.secret());
    let form = format!("form_token={}", token.for_forms());
    let mut open = Vec::new();
    for (address, _) in ADDRESSES {
        let url = format!("http://{server}{address}");
        let page = client.get(&url).header("cookie", &cookie).send();
        let sent = client
            .post(&url)
            .header("cookie", &cookie)
            .body(form.clone());
        let (page, sent) = (page.await.unwrap(), sent.send().await.unwrap());
        assert_eq!(page.status(), sent.status(), "{address}");
        match page.status() {
            StatusCode::OK => open.push(address),
            StatusCode::SEE_OTHER => {
                let location = page.headers()["location"].to_str().unwrap();
                assert_eq!(location, format!("/sign-in?next=%2F{}", &address[1..]));
                assert_eq!(sent.headers()["location"], "/sign-in");
            }
            status => assert_eq!(status, StatusCode::FORBIDDEN, "{address}"),
        }
    }
    open
}

/// An outside call needs no form token, and gets nothing from the session of the browser that some
/// site made send it. What is not registered as one still needs the token.
async fn check_outside_call(server: SocketAddr, session: &Token) {
    let cookie = format!("warder_session={}", session.secret());
    let form = format!("form_token={}", session.for_forms());
    let send = async |address: &str, body: &str| {
        let request = reqwest::Client::new()
            .post(format!("http://{server}{address}"))
            .header("cookie", &cookie)
            .body(body.to_owned());
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    };
    let answered = |signed_in: &str| (200, signed_in.to_owned());
    assert_eq!(send("/outside", "").await, answered("false"));
    assert_eq!(send("/outside", &form).await, answered("false"));
    assert_eq!(send("/form", "").await.0, 403);
    assert_eq!(send("/form", &form).await, answered("true"));
}

#[tokio::test]
async fn each_request_is_checked_against_the_role_the_member_has_then() {
    let data_dir = tempfile::tempdir().unwrap();
    let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap()).clock();
    let storage = Storage::open(data_dir.path(), &clock).unwrap();
    let people = People::new(storage.clone(), clock.clone(), Arc::new(NoExtension));
    let projects = Projects::load(storage.clone(), clock.clone());
    let projects = projects.await.unwrap();
    let disk = Arc::new(SystemDisk);
    let data = data_dir.path().to_owned();
    let keeping = Keeping::load(
        storage.clone(),
        clock.clone(),
        disk.clone(),
        data,
        Arc::new(NoExtension),
    );
    let keeping = keeping.await.unwrap();
    let settings = BackupSettings {
        daily: false,
        speed: None,
    };
    let backups = Backups::load(
        storage.clone(),
        clock.clone(),
        keeping.clone(),
        disk,
        settings,
    );
    let backups = backups.await.unwrap();
    let losses = Losses::new(storage.clone(), clock.clone(), keeping.clone(), &[]);
    let base: BaseUrl = "http://example.com".parse().unwrap();
    let links = Links::new(base, false);
    let outbound = Outbound::default();
    let closed = projects.closed_organisations().clone();
    let on = (clock.clone(), storage.clone());
    let no_mail_server = Configured {
        fixed: None,
        key: None,
    };
    let mailer = Mailer::start(no_mail_server, links.base(), on, closed);
    let (mailer, _sending) = mailer.await.unwrap();
    let channels = Channels::new(
        storage.clone(),
        clock.clone(),
        links.clone(),
        outbound,
        mailer.clone(),
        crate::room::Sharing::Projects,
    );
    let taken = Taken::default();
    let health = Health::new(
        storage.clone(),
        clock.clone(),
        keeping.clone(),
        losses.clone(),
        (channels.clone(), mailer.clone()),
        backups,
        taken.clone(),
    );
    let server = serve(App {
        mailer,
        added: Arc::new(crate::pages::Added::none()),
        clock: clock.clone(),
        links,
        channels,
        people: people.clone(),
        issues: Issues::new(storage.clone(), clock.clone()),
        logs: Logs::new(storage.clone(), Live::default(), clock.clone()),
        cron_monitors: CronMonitors::new(storage.clone(), clock.clone()),
        ingest: Ingest::new(
            projects.clone(),
            losses.clone(),
            storage.clone(),
            keeping.clone(),
            clock,
            taken,
            Extended::none(),
        ),
        losses,
        keeping,
        health,
        projects,
    })
    .await;

    let visitor = Token::random();
    assert_eq!(open_with(server, &visitor).await, ["/anyone"]);

    let code = people.setup_code().await.unwrap().unwrap();
    let setup = Setup {
        code: code.to_owned(),
        organisation: "Acme".to_owned(),
        name: "Amira".to_owned(),
        email: "amira@example.com".to_owned(),
        password: "correct horse battery".to_owned(),
    };
    let Ok(session) = people.set_up(setup, &visitor).await else {
        panic!("setup is open")
    };
    check_outside_call(server, &session).await;
    for (role, opens) in [
        (Role::Owner, 6),
        (Role::Admin, 5),
        (Role::Contributor, 4),
        (Role::Viewer, 3),
    ] {
        let change = move |transaction: &Transaction<'_>| {
            transaction.execute("UPDATE members SET role = ?1", [role.stored()])?;
            Ok::<_, storage::Error>(())
        };
        storage.write(change).await.unwrap();
        let expected: Vec<_> = ADDRESSES[..opens]
            .iter()
            .map(|(address, _)| *address)
            .collect();
        assert_eq!(open_with(server, &session).await, expected, "{role:?}");
    }

    let remove = |transaction: &Transaction<'_>| {
        transaction.execute("DELETE FROM members", [])?;
        Ok::<_, storage::Error>(())
    };
    storage.write(remove).await.unwrap();
    assert_eq!(open_with(server, &session).await, ["/anyone", "/signed-in"]);
}
