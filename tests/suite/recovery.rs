//! `warder recover`, which gets someone back in who can no longer sign in.
//!
//! The command is always the built binary. Most servers are in this process, so that the test can move
//! their clock; the command reaches them through the same socket.

use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

use crate::support::{
    browser::{Browser, Page},
    people::{PASSWORD, join, set_up, set_up_in},
    process::{Exited, WarderProcess, command, link_in, recover, recovery_link},
    server::TestServer,
};

const AMIRA: &str = "amira@example.com";
const BILAL: &str = "bilal@example.com";
const NEW_PASSWORD: &str = "a new battery staple";

/// Opens a link that was printed for `server` in a browser of its own, and sets the new password.
async fn use_link(server: &TestServer, link: &str) -> Page {
    let address = link.strip_prefix(server.origin()).unwrap();
    let mut browser = Browser::new(server);
    let page = browser.open(address).await;
    set_password(&mut browser, &page, NEW_PASSWORD).await
}

async fn set_password(browser: &mut Browser, page: &Page, password: &str) -> Page {
    let fields = [("password", password)];
    browser.submit(page, "Set password", &fields).await
}

async fn sign_in(server: &TestServer, password: &str) -> Page {
    let mut browser = Browser::new(server);
    let page = browser.open("/sign-in").await;
    let fields = [("email", AMIRA), ("password", password)];
    browser.submit(&page, "Sign in", &fields).await
}

#[track_caller]
fn has_ended(page: &Page) {
    assert_eq!(page.status, 410, "{}", page.html);
    assert!(page.html.contains("This link does not work any more"));
}

fn error(output: &std::process::Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    str::from_utf8(&output.stderr).unwrap()
}

#[tokio::test]
async fn the_link_lets_the_user_set_a_new_password_and_signs_them_in() {
    let server = TestServer::start().await;
    let (mut signed_in, _) = set_up(&server).await;
    let link = recovery_link(server.data_dir(), " Amira@example.com").await;
    let address = link.strip_prefix(server.origin()).unwrap();

    let mut browser = Browser::new(&server);
    let page = browser.open(address).await;
    page.shows(AMIRA);
    // Nothing has changed yet.
    assert_eq!(signed_in.open("/").await.address, "/");
    let dashboard = set_password(&mut browser, &page, NEW_PASSWORD).await;

    assert_eq!(dashboard.address, "/");
    dashboard.shows("Amira Khan");
    assert_eq!(browser.open("/projects").await.address, "/projects");
    // Whoever was signed in before is not any more, and the old password is gone.
    assert_eq!(signed_in.open("/").await.address, "/sign-in");
    assert_eq!(sign_in(&server, PASSWORD).await.status, 422);
    sign_in(&server, NEW_PASSWORD).await.shows("Amira Khan");
}

#[tokio::test]
async fn the_link_works_once() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let link = recovery_link(server.data_dir(), AMIRA).await;
    let other = recovery_link(server.data_dir(), AMIRA).await;
    assert_ne!(link, other);
    let address = link.strip_prefix(server.origin()).unwrap();
    let mut late = Browser::new(&server);
    // Programs that check links open them first, and a password that is refused does not use it up.
    let still_open = late.open(address).await;
    let refused = set_password(&mut late, &still_open, "too short").await;
    assert_eq!(refused.status, 422);
    assert!(refused.html.contains("Use at least 12 characters."));

    use_link(&server, &link).await.shows("Amira Khan");

    has_ended(&late.open(address).await);
    has_ended(&set_password(&mut late, &still_open, "mallory's password").await);
    sign_in(&server, NEW_PASSWORD).await.shows("Amira Khan");
    // Nor does any other that was made before.
    let other = other.strip_prefix(server.origin()).unwrap();
    has_ended(&late.open(other).await);
    has_ended(&late.open("/password/nonsense").await);
}

#[tokio::test]
async fn of_many_who_use_the_link_at_once_one_sets_the_password() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let link = recovery_link(server.data_dir(), AMIRA).await;
    let address = link.strip_prefix(server.origin()).unwrap();
    let mut people = Vec::new();
    for number in 0..4 {
        let mut browser = Browser::new(&server);
        let page = browser.open(address).await;
        people.push(async move {
            let password = format!("the password of {number}");
            set_password(&mut browser, &page, &password).await.status
        });
    }
    // Only now, as the first to set it ends the link for whoever has not opened it yet.
    let people: Vec<_> = people.into_iter().map(tokio::spawn).collect();
    let mut answers = Vec::new();
    for person in people {
        answers.push(person.await.unwrap());
    }
    answers.sort_unstable();
    assert_eq!(answers, [200, 410, 410, 410]);
}

#[tokio::test]
async fn the_link_ends_after_one_hour() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let hour = Duration::from_secs(60 * 60);
    let link = recovery_link(server.data_dir(), AMIRA).await;
    let address = link.strip_prefix(server.origin()).unwrap();
    let mut browser = Browser::new(&server);

    server.clock.advance(hour - Duration::from_secs(1));
    let page = browser.open(address).await;
    page.shows("Set a new password");
    server.clock.advance(Duration::from_secs(1));
    has_ended(&browser.open(address).await);
    has_ended(&set_password(&mut browser, &page, NEW_PASSWORD).await);
    sign_in(&server, PASSWORD).await.shows("Amira Khan");
}

#[tokio::test]
async fn the_link_leads_to_the_base_url() {
    let server = TestServer::start_at("https://example.com/tools/warder").await;
    set_up(&server).await;
    let link = recovery_link(server.data_dir(), AMIRA).await;
    assert!(
        link.starts_with("https://example.com/tools/warder/password/"),
        "{link}"
    );
    use_link(&server, &link).await.shows("Amira Khan");
}

#[tokio::test]
async fn the_user_becomes_owner_only_if_there_is_none() {
    let server = TestServer::start().await;
    let (mut owner, _) = set_up(&server).await;
    join(&server, &mut owner, ("Bilal Aziz", BILAL), "viewer").await;
    let link = recovery_link(server.data_dir(), BILAL).await;
    let dashboard = use_link(&server, &link).await;
    dashboard.shows("Bilal Aziz");
    dashboard.shows("<span>Viewer</span>");

    let server = server.stop().await.with_role("admin").await.start().await;
    let link = recovery_link(server.data_dir(), BILAL).await;
    let dashboard = use_link(&server, &link).await;
    dashboard.shows("<span>Owner</span>");
    // Only the one who was recovered, and now there is an Owner.
    let link = recovery_link(server.data_dir(), AMIRA).await;
    let dashboard = use_link(&server, &link).await;
    dashboard.shows("Amira Khan");
    dashboard.shows("<span>Admin</span>");
}

#[tokio::test]
async fn an_unknown_address_gives_a_clear_error() {
    let server = TestServer::start().await;
    set_up(&server).await;
    let expected = "error: no User has the email address nobody@example.com\n";
    let refused = recover(server.data_dir(), "nobody@example.com").await;
    assert_eq!(error(&refused), expected);

    let stopped = server.stop().await;
    let refused = recover(stopped.data_dir(), "nobody@example.com").await;
    assert_eq!(error(&refused), expected);
}

#[tokio::test]
async fn only_the_user_warder_runs_as_can_open_the_socket() {
    // Others may look into a directory that was there before.
    let data_dir = tempfile::tempdir().unwrap();
    fs::set_permissions(data_dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let warder = WarderProcess::start(data_dir.path());
    let socket = data_dir.path().join("socket");
    let mode = fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    assert!(warder.stop().status.success());
    assert!(!socket.exists());
}

/// Sets Warder up as a process.
async fn set_up_process(data_dir: &Path) -> WarderProcess {
    let warder = WarderProcess::start(data_dir);
    set_up_in(Browser::at(warder.url(""), warder.url("")), "").await;
    warder
}

/// Uses a link at `warder`, whatever address it begins with, and stops that.
async fn use_link_and_stop(warder: WarderProcess, link: &str) -> Exited {
    let (_, token) = link.rsplit_once('/').unwrap();
    let mut browser = Browser::at(warder.url(""), warder.url(""));
    let page = browser.open(&format!("/password/{token}")).await;
    let dashboard = set_password(&mut browser, &page, NEW_PASSWORD).await;
    dashboard.shows("Amira Khan");
    let exited = warder.stop();
    let log = format!("{:?}", exited.log);
    assert!(log.contains(AMIRA), "{log}");
    assert!(!log.contains(token), "{log}");
    assert_eq!(exited.logged("set a new password through a link"), 1);
    exited
}

#[tokio::test]
async fn the_running_server_makes_the_link_and_logs_each_recovery_without_it() {
    let data_dir = tempfile::tempdir().unwrap();
    let warder = set_up_process(data_dir.path()).await;
    let link = recovery_link(data_dir.path(), AMIRA).await;
    assert!(link.starts_with(&warder.url("/password/")), "{link}");
    let exited = use_link_and_stop(warder, &link).await;
    assert_eq!(exited.logged("made a link to set a new password"), 1);
}

#[tokio::test]
async fn without_a_server_the_command_makes_the_link_itself() {
    let data_dir = tempfile::tempdir().unwrap();
    // One was killed, and left its socket. The other stopped.
    for is_killed in [true, false] {
        let data_dir = data_dir.path().join(is_killed.to_string());
        let warder = set_up_process(&data_dir).await;
        if is_killed {
            warder.kill();
            assert!(data_dir.join("socket").exists());
        } else {
            warder.stop();
        }

        let base_url = ["--base-url", "https://example.com/warder"];
        let arguments = [&["recover", AMIRA], &base_url[..]].concat();
        let output = command(&data_dir, &arguments, &[]).await;
        let link = link_in(&output);
        assert!(
            link.starts_with("https://example.com/warder/password/"),
            "{link}"
        );
        let printed = str::from_utf8(&output.stdout).unwrap();
        assert!(printed.contains("No server is running"), "{printed}");
        assert_eq!(output.stderr, b"");

        let warder = WarderProcess::start(&data_dir);
        // The new server has a socket of its own.
        let refused = recover(&data_dir, "nobody@example.com").await;
        assert!(error(&refused).contains("no User has"));
        let exited = use_link_and_stop(warder, &link).await;
        assert_eq!(exited.logged("a command was not done"), 1);
    }
}

#[tokio::test]
async fn a_directory_without_data_is_refused_and_left_alone() {
    let parent = tempfile::tempdir().unwrap();
    let mistyped = parent.path().join("mistyped");
    let refused = recover(&mistyped, AMIRA).await;
    assert!(error(&refused).contains("there is no data of Warder in"));
    assert!(!mistyped.exists());
}

#[tokio::test]
async fn a_server_that_is_still_starting_is_not_gone_around() {
    let server = TestServer::start().await;
    set_up(&server).await;
    // It has the data directory open, but its socket is not there.
    fs::remove_file(server.data_dir().join("socket")).unwrap();
    let refused = recover(server.data_dir(), AMIRA).await;
    assert!(error(&refused).contains("try again in a moment"));
}
