//! The daily update of a standalone server, and going back to the version before it when the new one fails.
//!
//! The first tests run the built binary as both versions, on the host. Those after it run the installer's update on a
//! clean Linux server with systemd in Docker, with releases made up by the test in place of GitHub Releases. They need
//! Docker, so they run only when asked: `cargo test --locked updating:: -- --ignored`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
    time::SystemTime,
};

use serde_json::json;

use crate::support::{
    browser::Browser,
    linux::{LinuxServer, Ran, arch, release},
    people::set_up_in,
    process::{WARDER, command},
    sdk::{Sdk, create_project, event_id, logs_envelope, open_until_it_shows},
};

/// What the update puts in the data directory while it is under way, and what the server looks for.
const UPDATING: &str = "updating";

#[track_caller]
fn printed(output: &Output) -> &str {
    assert!(output.status.success(), "{output:?}");
    str::from_utf8(&output.stdout).unwrap()
}

/// Takes a backup through `warder backup`, and returns where it is.
async fn back_up(data_dir: &Path) -> PathBuf {
    let output = command(data_dir, &["backup"], &[]).await;
    let printed = printed(&output);
    let (_, path) = printed.split_once(" to ").expect(printed);
    PathBuf::from(path.trim_end().trim_end_matches('.'))
}

/// A Log of now, by the system's clock, which the binary uses.
fn now_log(message: &str) -> serde_json::Value {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    json!({ "timestamp": now.unwrap().as_secs_f64(), "level": "info", "body": message })
}

/// Sends an Event and a Log with `message`, and waits until both are shown.
async fn send(sdk: &Sdk, browser: &mut Browser, number: usize, message: &str) {
    sdk.capture(&event_id(number), &json!({ "message": message }))
        .await;
    let answer = sdk.send(logs_envelope(&[now_log(message)])).await;
    assert_eq!(answer.status, 200);
    open_until_it_shows(browser, "/projects/1/issues", message).await;
    open_until_it_shows(browser, "/projects/1/logs", message).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_both_versions_took_during_an_update_is_kept_when_it_goes_back_to_the_backup() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("data");
    let warder = WARDER.start(&data_dir);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    send(&sdk, &mut browser, 1, "Before the update").await;

    // As the update does it: it says that it is under way, and takes a backup while the server goes on.
    fs::write(data_dir.join(UPDATING), "").unwrap();
    let backup = back_up(&data_dir).await;
    send(&sdk, &mut browser, 2, "After the backup").await;
    assert!(warder.stop().status.success());

    // The new version, which takes and processes data, and then fails.
    let warder = WARDER.start(&data_dir);
    let cookies = browser.cookies.clone();
    let mut browser = Browser::at(warder.url(""), warder.url(""));
    browser.cookies = cookies;
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    send(&sdk, &mut browser, 3, "While it was watched").await;
    warder.kill();

    let output = command(
        &data_dir,
        &["restore", "--after-update", backup.to_str().unwrap()],
        &[],
    )
    .await;
    let printed = printed(&output);
    assert!(
        printed.contains("and took over the 4 envelopes that arrived after it"),
        "{printed}"
    );
    assert!(!printed.contains("muted"), "{printed}");
    fs::remove_file(data_dir.join(UPDATING)).unwrap();

    let warder = WARDER.start(&data_dir);
    let cookies = browser.cookies.clone();
    let mut browser = Browser::at(warder.url(""), warder.url(""));
    browser.cookies = cookies;
    let last = "While it was watched";
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", last).await;
    let mut issues: Vec<_> = issues
        .issues()
        .into_iter()
        .map(|issue| (issue.title, issue.events))
        .collect();
    issues.sort();
    let once = |title: &str| (title.to_owned(), "1 Event".to_owned());
    assert_eq!(
        issues,
        [
            once("After the backup"),
            once("Before the update"),
            once("While it was watched")
        ]
    );
    let logs = open_until_it_shows(&mut browser, "/projects/1/logs", last).await;
    let mut logs: Vec<_> = logs.logs().into_iter().map(|log| log.message).collect();
    logs.sort();
    assert_eq!(
        logs,
        [
            "After the backup",
            "Before the update",
            "While it was watched"
        ]
    );
    // It is the server that was in use, so it alerts as before.
    let health = browser.open("/organisation/self-health").await;
    let notifications = health.section("Notifications").unwrap();
    assert!(
        notifications.ends_with(" Nothing holds them back."),
        "{notifications}"
    );
    assert!(warder.stop().status.success());
}

/// A release for the server's processor with `binary` in place of Warder's, and the installer of this one.
fn put_latest(server: &LinuxServer, binary: &[u8]) -> String {
    let name = format!("warder-linux-{}", arch());
    let directory = tempfile::tempdir().unwrap();
    for file in fs::read_dir(release()).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), directory.path().join(file.file_name())).unwrap();
    }
    fs::write(directory.path().join(&name), binary).unwrap();
    server.put_release(directory.path(), "latest/download");
    server.must(&format!(
        "cd /srv/releases/latest/download && grep -v ' {name}$' SHA256SUMS > sums \
        && sha256sum {name} >> sums && mv sums SHA256SUMS"
    ));
    installed_checksum_of(server, &format!("/srv/releases/latest/download/{name}"))
}

/// A release of `version`, or the latest, with `binary` in place of Warder's and `installer` in place of its installer, each
/// as it is in the release if `None`.
fn put_version(
    server: &LinuxServer,
    version: &str,
    binary: Option<&[u8]>,
    installer: Option<&[u8]>,
) {
    let directory = tempfile::tempdir().unwrap();
    for file in fs::read_dir(release()).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), directory.path().join(file.file_name())).unwrap();
    }
    let name = format!("warder-linux-{}", arch());
    for (name, made_up) in [(&*name, binary), ("install.sh", installer)] {
        if let Some(made_up) = made_up {
            fs::write(directory.path().join(name), made_up).unwrap();
        }
    }
    let path = match version {
        "latest" => "latest/download".to_owned(),
        version => format!("download/{version}"),
    };
    server.put_release(directory.path(), &path);
    server.must(&format!(
        "cd /srv/releases/{path} && grep -v ' {name}$' SHA256SUMS | grep -v ' install.sh$' > sums \
        && sha256sum {name} install.sh >> sums && mv sums SHA256SUMS"
    ));
}

/// The installer of this release, which fails as soon as an update hands it the files, before it changes anything.
fn failing_installer() -> Vec<u8> {
    let installer = fs::read_to_string(release().join("install.sh")).unwrap();
    let (shebang, rest) = installer.split_once('\n').unwrap();
    let fails = "if [ -n \"${WARDER_FILES:-}\" ]; then echo 'it broke' >&2; exit 1; fi";
    format!("{shebang}\n{fails}\n{rest}").into_bytes()
}

/// A release that is good: Warder's own binary, with one more byte after it, which nothing reads.
fn good_release() -> Vec<u8> {
    let mut binary = fs::read(release().join(format!("warder-linux-{}", arch()))).unwrap();
    binary.push(0);
    binary
}

/// A release that is a script, which says that it is a new version and then does `start` in place of the server.
fn made_up_release(start: &str) -> Vec<u8> {
    format!(
        "#!/bin/sh\n\
        case \"${{1:-}}\" in\n\
        --version) echo 'warder 9.0.0'; exit 0 ;;\n\
        status) echo 'error: processing is stuck' >&2; exit 1 ;;\n\
        esac\n\
        {start}\n"
    )
    .into_bytes()
}

fn installed_checksum_of(server: &LinuxServer, path: &str) -> String {
    let sum = server.must(&format!("sha256sum {path}"));
    sum.split_whitespace().next().unwrap().to_owned()
}

fn installed(server: &LinuxServer) -> String {
    installed_checksum_of(server, "/usr/local/lib/warder/warder")
}

/// What the daily update logged, in all its runs.
fn update_log(server: &LinuxServer) -> String {
    server.must("journalctl --no-pager --output cat --unit warder-update.service")
}

/// Installs Warder, and stops the daily timer, so that only the test starts the update. A new version is watched for
/// `watch` seconds.
fn installed_server(watch: u32) -> LinuxServer {
    let server = LinuxServer::start();
    server.install_with_tls();
    server.must(&format!(
        "systemctl disable --now --quiet warder-update.timer \
        && mkdir -p /etc/systemd/system/warder-update.service.d \
        && printf '[Service]\\nEnvironment=WARDER_WATCH={watch}\\n' \
            > /etc/systemd/system/warder-update.service.d/watch.conf \
        && systemctl daemon-reload"
    ));
    server
}

/// Runs the daily update, as its timer does.
fn update_daily(server: &LinuxServer) -> Ran {
    server.root("systemctl start warder-update.service")
}

#[test]
#[ignore = "needs Docker"]
fn a_new_release_is_installed_every_day_or_by_a_command_after_a_backup_unless_the_operator_turns_it_off()
 {
    let server = LinuxServer::start();
    server.install_with_tls();
    let enabled = server.root("systemctl is-enabled warder-update.timer");
    assert_eq!(enabled.stdout.trim(), "enabled");
    let calendar =
        server.must("systemctl show --property TimersCalendar --value warder-update.timer");
    assert!(calendar.contains("OnCalendar=*-*-* 00:00:00"), "{calendar}");
    // So that it does not start by itself during the test.
    server.must("systemctl disable --now --quiet warder-update.timer");

    let daily = update_daily(&server);
    assert!(daily.succeeded, "{}", update_log(&server));
    assert!(
        update_log(&server).contains("is installed already, so there is nothing to update"),
        "{}",
        update_log(&server)
    );

    let (pid, certificate, old) = (server.main_pid(), server.certificate(), installed(&server));
    // A new server has taken none yet.
    let backups = server
        .root("ls /var/lib/warder/backups")
        .stdout
        .lines()
        .count();
    let new = put_latest(&server, &good_release());
    let asked = server.operator("sudo WARDER_WATCH=1 warder update");
    assert!(asked.succeeded, "{}\n{}", asked.stdout, asked.stderr);
    assert!(
        asked.stdout.contains("runs, and is kept"),
        "{}",
        asked.stdout
    );
    assert_ne!(new, old);
    assert_eq!(installed(&server), new);
    assert_ne!(server.main_pid(), pid);
    assert_eq!(server.certificate(), certificate);
    let after = server.must("ls /var/lib/warder/backups").lines().count();
    assert_eq!(after, backups + 1);
    server.must("! test -e /var/lib/warder/updating");

    // Installing again, as on another day, leaves the daily update off.
    let again = server.install("");
    assert!(again.succeeded, "{}", again.stderr);
    let enabled = server.root("systemctl is-enabled warder-update.timer");
    assert_eq!(enabled.stdout.trim(), "disabled");
    let asked = server.operator("warder update");
    assert!(!asked.succeeded);
    assert_eq!(
        asked.stderr.trim(),
        "error: run it as root: sudo warder update"
    );
}

#[test]
#[ignore = "needs Docker"]
fn an_update_gives_a_server_without_an_installation_key_one_and_keeps_all_else_that_was_set() {
    let server = installed_server(1);
    let before = server.without_key();
    assert_eq!(server.key(), "");
    put_latest(&server, &good_release());
    let daily = update_daily(&server);
    assert!(daily.succeeded, "{}", update_log(&server));

    let key = server.key();
    assert!(key.len() >= 32, "{key}");
    let after = server.must("cat /etc/warder/warder.env");
    let added = after.strip_prefix(&before).unwrap();
    assert!(added.contains(&format!("\nSECRET_KEY_BASE=\"{key}\"\n")));
    let settings = |text: &str| text.lines().filter(|it| it.contains('=')).count();
    assert_eq!(settings(added), 1, "{added}");
    let rights = server.must("stat --format '%U %G %a' /etc/warder/warder.env");
    assert_eq!(rights.trim(), "root ops 640");
    assert_eq!(server.must("ls /etc/warder").trim(), "warder.env");
    assert!(!update_log(&server).contains(&key));

    // The next one leaves it.
    let mut next = good_release();
    next.push(0);
    put_latest(&server, &next);
    let daily = update_daily(&server);
    assert!(daily.succeeded, "{}", update_log(&server));
    assert_eq!(server.must("cat /etc/warder/warder.env"), after);
}

#[test]
#[ignore = "needs Docker"]
fn a_release_that_does_not_start_or_is_not_well_is_undone_and_not_tried_again_every_day() {
    let server = installed_server(1);
    let (pid, certificate, old) = (server.main_pid(), server.certificate(), installed(&server));

    let crashes = made_up_release("echo 'it crashed' >&2; exit 1");
    put_latest(&server, &crashes);
    let daily = update_daily(&server);
    assert!(!daily.succeeded);
    let log = update_log(&server);
    assert!(log.contains("warder 9.0.0 did not start"), "{log}");
    assert!(
        log.contains("so the version before it and its data come back"),
        "{log}"
    );
    assert!(log.contains("Went back to the backup taken"), "{log}");
    assert_eq!(installed(&server), old);
    assert_ne!(server.main_pid(), "0");
    assert_ne!(server.main_pid(), pid);
    assert_eq!(server.certificate(), certificate);
    server.must("! test -e /var/lib/warder/updating");

    let pid = server.main_pid();
    let daily = update_daily(&server);
    assert!(daily.succeeded, "{}", update_log(&server));
    assert!(
        update_log(&server).contains("warder 9.0.0 failed here before, so it is not tried again"),
        "{}",
        update_log(&server)
    );
    assert_eq!(server.main_pid(), pid);

    // One that starts, but is not well. Another version, as the failure of one is kept by its version.
    let unwell =
        made_up_release("echo '{\"fields\":{\"message\":\"listening\"}}'; exec sleep infinity");
    let unwell = String::from_utf8(unwell).unwrap().replace("9.0.0", "9.0.1");
    put_latest(&server, unwell.as_bytes());
    let daily = update_daily(&server);
    assert!(!daily.succeeded);
    let log = update_log(&server);
    assert!(
        log.contains("warder 9.0.1 is not well: processing is stuck"),
        "{log}"
    );
    assert_eq!(installed(&server), old);
    assert_eq!(server.certificate(), certificate);
    server.must("! test -e /var/lib/warder/updating");
}

#[test]
#[ignore = "needs Docker"]
fn a_release_whose_migration_fails_is_undone_with_the_data_that_it_changed() {
    let server = installed_server(1);
    let (certificate, old) = (server.certificate(), installed(&server));
    // As a release with two new migrations, of which the second fails, leaves the database.
    let migrates = made_up_release(
        "sqlite3 /var/lib/warder/warder.sqlite3 \"CREATE TABLE newer (id INTEGER PRIMARY KEY); \
        INSERT INTO migrations (name, applied_at) VALUES ('9998_newer', 0);\"; \
        echo 'the migration 9999_newest failed' >&2; exit 1",
    );
    put_latest(&server, &migrates);
    let asked = server.operator("sudo warder update");
    assert!(!asked.succeeded, "{}", asked.stdout);
    assert!(
        asked.stdout.contains("its data come back"),
        "{}",
        asked.stdout
    );

    // The version before could not open the data that the new one changed.
    assert_eq!(installed(&server), old);
    assert_eq!(server.certificate(), certificate);
    let migrations = server.must(
        "sqlite3 /var/lib/warder/warder.sqlite3 \"SELECT count(*) FROM migrations WHERE name > '9'\"",
    );
    assert_eq!(migrations.trim(), "0");
}

#[test]
#[ignore = "needs Docker"]
fn an_update_cut_off_by_a_loss_of_power_goes_back_before_the_server_starts() {
    // It watches the new version long enough to be cut off meanwhile.
    let server = installed_server(3600);
    let (certificate, old) = (server.certificate(), installed(&server));
    let new = put_latest(&server, &good_release());
    server.must("systemctl start --no-block warder-update.service");
    server.must(
        "timeout 120 sh -c 'until journalctl --output cat --unit warder-update.service \
        | grep -q \"^warder: watching\"; do sleep 0.1; done'",
    );
    assert_eq!(installed(&server), new);

    server.cut_power();
    assert_eq!(server.certificate(), certificate);
    assert_eq!(installed(&server), old);
    server.must("! test -e /var/lib/warder/updating");
    let recovered =
        server.must("journalctl --no-pager --output cat --unit warder-recovery.service");
    assert!(
        recovered
            .contains("an update was cut off, so the version before it and its data come back"),
        "{recovered}"
    );
    let daily = update_daily(&server);
    assert!(daily.succeeded, "{}", update_log(&server));
    assert!(
        update_log(&server).contains("failed here before"),
        "{}",
        update_log(&server)
    );
}

#[test]
#[ignore = "needs Docker"]
fn installing_another_release_over_an_installation_is_an_update_that_can_go_back() {
    let server = installed_server(1);
    let (pid, certificate, old) = (server.main_pid(), server.certificate(), installed(&server));
    let crashes = made_up_release("echo 'it crashed' >&2; exit 1");
    put_version(&server, "v9.0.0", Some(&crashes), None);
    let install = || server.install("WARDER_VERSION=v9.0.0 WARDER_WATCH=1");

    // Not while an update is under way, nor once one was cut off.
    server.must(
        "systemd-run --quiet --unit=holder flock /run/warder-update.lock sleep infinity \
        && timeout 60 sh -c 'while flock -n /run/warder-update.lock true; do sleep 0.1; done'",
    );
    let refused = install();
    assert!(!refused.succeeded, "{}", refused.stdout);
    assert_eq!(refused.stderr.trim(), "warder: another update is under way");
    server.must("systemctl stop holder");
    server.must("touch /var/lib/warder/updating");
    let refused = install();
    assert!(!refused.succeeded, "{}", refused.stdout);
    assert!(
        refused.stderr.contains("an update was cut off"),
        "{}",
        refused.stderr
    );
    assert_eq!(
        (installed(&server), server.main_pid()),
        (old.clone(), pid.clone())
    );
    server.must("rm /var/lib/warder/updating");

    let failed = install();
    assert!(!failed.succeeded, "{}", failed.stdout);
    assert!(
        failed.stdout.contains(concat!(
            "updating warder ",
            env!("CARGO_PKG_VERSION"),
            " to warder 9.0.0"
        )),
        "{}",
        failed.stdout
    );
    assert!(
        failed.stdout.contains("its data come back"),
        "{}",
        failed.stdout
    );
    assert_eq!(installed(&server), old);
    assert_ne!(server.main_pid(), "0");
    assert_eq!(server.certificate(), certificate);
    server.must("! test -e /var/lib/warder/updating");
}

#[test]
#[ignore = "needs Docker"]
fn a_release_that_changes_only_the_installer_and_fails_is_not_tried_again_every_day() {
    let server = installed_server(1);
    let old = installed(&server);
    put_version(&server, "latest", None, Some(&failing_installer()));
    let daily = update_daily(&server);
    assert!(!daily.succeeded);
    assert!(
        update_log(&server).contains("it broke"),
        "{}",
        update_log(&server)
    );
    assert_eq!(installed(&server), old);

    let pid = server.main_pid();
    let daily = update_daily(&server);
    assert!(daily.succeeded, "{}", update_log(&server));
    assert!(
        update_log(&server).contains("failed here before, so it is not tried again"),
        "{}",
        update_log(&server)
    );
    assert_eq!(server.main_pid(), pid);
}
