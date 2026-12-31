//! Backups, which the server takes every day or when `warder backup` asks, and `warder restore`.
//!
//! The commands are always the built binary. Most servers are in this process, so that the test can move their clock;
//! the commands reach them through the same socket.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
    time::{Duration, Instant, SystemTime},
};

use serde_json::json;
use tokio::sync::watch;

use crate::support::{
    PATIENCE,
    browser::{Browser, Page},
    people::{set_up, set_up_in},
    process::{WARDER, command},
    sdk::{Sdk, create_project, envelope, event_id, log, logs_envelope, open_until_it_shows},
    server::TestServer,
    soon,
};

/// Takes a backup through `warder backup`, with `arguments` after it, and returns where it is.
pub async fn back_up(data_dir: &Path, arguments: &[&str]) -> PathBuf {
    let output = command(data_dir, &[&["backup"], arguments].concat(), &[]).await;
    let printed = printed(&output);
    let (_, path) = printed.split_once(" to ").expect(printed);
    let path = path.lines().next().unwrap().trim_end_matches('.');
    PathBuf::from(path)
}

#[track_caller]
fn printed(output: &Output) -> &str {
    assert!(output.status.success(), "{output:?}");
    str::from_utf8(&output.stdout).unwrap()
}

/// Why a command was not done.
#[track_caller]
fn refused(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"");
    str::from_utf8(&output.stderr).unwrap()
}

async fn restore(backup: &Path, data_dir: &Path) -> Output {
    command(data_dir, &["restore", backup.to_str().unwrap()], &[]).await
}

async fn open_self_health(browser: &mut Browser) -> Page {
    browser.open("/organisation/self-health").await
}

/// A server with an Owner, a Project with an Event, a Log and a Cron Monitor.
async fn filled() -> (TestServer, Browser, Sdk) {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    sdk.capture(&event_id(1), &json!({ "message": "Card declined" }))
        .await;
    sdk.log(&[log(1.0, "Paid order 7")]).await;
    let schedule = json!({ "schedule": { "type": "crontab", "value": "0 * * * *" } });
    let check_in = json!({ "monitor_slug": "nightly", "status": "ok", "monitor_config": schedule });
    sdk.check_in(&check_in).await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "Card declined").await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid order 7").await;
    open_until_it_shows(&mut browser, "/projects/1/cron-monitors", "nightly").await;
    (server, browser, sdk)
}

#[tokio::test]
async fn a_backup_of_the_running_server_restores_on_another_with_notifications_muted() {
    let (server, browser, _) = filled().await;
    let backup = back_up(server.data_dir(), &[]).await;
    assert!(backup.starts_with(server.data_dir().join("backups")));

    let other = tempfile::tempdir().unwrap();
    let output = restore(&backup, other.path()).await;
    let printed = printed(&output);
    assert!(printed.contains("All Notifications are muted"), "{printed}");
    let restored = TestServer::start_in(other).await;
    let mut browser = browser.on(&restored);
    let issues = browser.open("/projects/1/issues").await;
    let preview = browser.open(&issues.issues()[0].link).await;
    let issue = browser.open(&preview.link("Open Issue").unwrap()).await;
    issue.shows("Card declined");
    assert!(!issue.html.contains("cannot be read"), "{}", issue.html);
    issue.shows_link("Payload as JSON");
    browser.open("/projects/1/logs").await.shows("Paid order 7");
    browser
        .open("/projects/1/cron-monitors")
        .await
        .shows("nightly");
    let health = open_self_health(&mut browser).await;
    health.shows_attention("All Notifications are muted.");
    let backups = health.section("Backups").unwrap();
    assert!(
        backups.contains("None was taken on this server yet."),
        "{backups}"
    );
}

#[tokio::test]
async fn neither_a_backup_nor_the_data_directory_holds_the_installation_key() {
    let data_dir = tempfile::tempdir().unwrap();
    let key = "k".repeat(64);
    let warder = WARDER.start_with(data_dir.path(), &[("SECRET_KEY_BASE", &key)]);
    let backup = back_up(data_dir.path(), &[]).await;
    assert!(backup.starts_with(data_dir.path()));
    for line in warder.stop().log {
        assert!(!line.to_string().contains(&key), "{line}");
    }
    let files = files_in(data_dir.path());
    assert!(files.iter().any(|file| file.starts_with(&backup)));
    for file in files {
        let bytes = fs::read(&file).unwrap();
        let holds_key = bytes.windows(key.len()).any(|it| it == key.as_bytes());
        assert!(!holds_key, "{}", file.display());
    }
}

#[tokio::test]
async fn a_damaged_or_incomplete_backup_is_refused_before_anything_changes() {
    let (server, mut browser, _) = filled().await;
    let elsewhere = tempfile::tempdir().unwrap();
    let directory = elsewhere.path().to_str().unwrap();
    let backup = back_up(server.data_dir(), &[directory]).await;
    assert!(backup.starts_with(elsewhere.path()), "{backup:?}");
    // Something new, which a restore would lose.
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    sdk.capture(&event_id(2), &json!({ "message": "After the backup" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "After the backup").await;
    let stopped = server.stop().await;

    let damaged = |name: &str| {
        let copy = elsewhere.path().join(name);
        copy_tree(&backup, &copy);
        copy
    };
    let flipped = damaged("flipped");
    let main = flipped.join("warder.sqlite3");
    let mut bytes = fs::read(&main).unwrap();
    let last = bytes.len() - 100;
    bytes[last] ^= 1;
    fs::write(&main, bytes).unwrap();
    let missing = damaged("missing");
    let payload = files_in(&missing.join("events"))[0].clone();
    fs::remove_file(&payload).unwrap();
    let unfinished = damaged("unfinished");
    fs::remove_file(unfinished.join("manifest.json")).unwrap();

    for (backup, why) in [
        (
            &flipped,
            "the backup is damaged: warder.sqlite3 does not hold what it did",
        ),
        (
            &missing,
            "it is not a complete backup of Warder: events/p1/",
        ),
        (
            &unfinished,
            "it is not a complete backup of Warder: it has no manifest",
        ),
    ] {
        let output = restore(backup, stopped.data_dir()).await;
        let said = refused(&output);
        assert!(
            said.starts_with(&format!("error: the backup was not restored: {why}")),
            "{said}"
        );
    }
    let empty = tempfile::tempdir().unwrap();
    let new = empty.path().join("new");
    assert!(!refused(&restore(&flipped, &new).await).is_empty());
    assert!(!new.exists());

    let server = stopped.start().await;
    let mut browser = browser.on(&server);
    let issues = browser.open("/projects/1/issues").await;
    issues.shows("After the backup");
    let health = open_self_health(&mut browser).await;
    assert!(!health.html.contains("Needs attention"), "{}", health.html);
}

#[tokio::test]
async fn a_backup_is_only_restored_while_no_server_runs_and_never_over_other_files() {
    let (server, _, _) = filled().await;
    let backup = back_up(server.data_dir(), &[]).await;
    let output = restore(&backup, server.data_dir()).await;
    let said = refused(&output);
    assert!(
        said.contains("a server runs on the data directory. Stop it first"),
        "{said}"
    );

    let other = tempfile::tempdir().unwrap();
    fs::write(other.path().join("notes.txt"), "mine").unwrap();
    let said = refused(&restore(&backup, other.path()).await).to_owned();
    assert!(
        said.contains("holds other files than Warder's data"),
        "{said}"
    );
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 1);
}

/// Copies the directory `from`, with all in it, to `to`.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// Every file below `directory`.
pub fn files_in(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_in(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// The backups in the data directory's own directory, by their names, which are when they were taken.
fn backups_in(data_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(data_dir.join("backups")) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Moves the clock so many days past the next daily backup, which is then taken, and waits until it is and the server
/// sleeps until the one after.
async fn next_daily_backup(server: &TestServer, days_late: u64) -> Vec<String> {
    let before = backups_in(server.data_dir()).len();
    let due = soon(async {
        loop {
            // Expiry is due at the start of a day, and backups at one in the night.
            let backups = server.clock.upkeep_deadlines();
            if let Some(due) = backups
                .into_iter()
                .find(|due| due.as_second() % 86_400 == 3600)
            {
                return due;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let taken = due + Duration::from_secs(days_late * 24 * 60 * 60);
    server.clock.advance(Duration::from_secs(
        taken.duration_since(server.clock.now()).as_secs() as u64,
    ));
    let next = taken + Duration::from_secs(24 * 60 * 60);
    soon(async {
        while !server.clock.upkeep_deadlines().contains(&next) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let after = backups_in(server.data_dir());
    assert!(after.len() <= before + 1, "{after:?}");
    after
}

#[tokio::test]
async fn a_standalone_server_takes_a_backup_every_day_and_keeps_them_for_30_days() {
    let server = TestServer::start_with_daily_backups().await;
    let (mut browser, _) = set_up(&server).await;
    // The first an hour after the first start, and then one every day.
    let backups = next_daily_backup(&server, 0).await;
    assert_eq!(backups, ["2030-01-01T01-00-00Z"]);
    let health = open_self_health(&mut browser).await;
    let section = health.section("Backups").unwrap();
    assert!(section.contains("One is taken every day into"), "{section}");
    assert!(
        section.contains("The last was taken 1 Jan 2030, 01:00 UTC."),
        "{section}"
    );
    next_daily_backup(&server, 0).await;
    // One that is late is taken once.
    let backups = next_daily_backup(&server, 28).await;
    assert_eq!(
        backups,
        [
            "2030-01-01T01-00-00Z",
            "2030-01-02T01-00-00Z",
            "2030-01-31T01-00-00Z"
        ]
    );
    // That is 30 days after the first. Once a backup is older, it goes.
    let backups = next_daily_backup(&server, 0).await;
    assert_eq!(
        backups,
        [
            "2030-01-02T01-00-00Z",
            "2030-01-31T01-00-00Z",
            "2030-02-01T01-00-00Z"
        ]
    );
    // Restarts change nothing.
    let server = server.stop().await.start().await;
    let backups = next_daily_backup(&server, 0).await;
    assert_eq!(backups[0], "2030-01-31T01-00-00Z");
    assert_eq!(backups[2], "2030-02-02T01-00-00Z");
}

#[tokio::test]
async fn a_backup_that_fails_for_want_of_room_leaves_the_others_and_is_shown() {
    let (server, mut browser, _) = filled().await;
    let first = back_up(server.data_dir(), &[]).await;
    server.clock.advance(Duration::from_secs(60));
    // The floor is 512 MiB.
    server.disk.set_available(512 * 1024 * 1024 - 1);
    let output = command(server.data_dir(), &["backup"], &[]).await;
    let said = refused(&output);
    assert!(
        said.contains("the backup failed: there is too little free space"),
        "{said}"
    );
    let name = first.file_name().unwrap().to_str().unwrap();
    assert_eq!(backups_in(server.data_dir()), [name]);
    assert!(first.join("manifest.json").is_file());

    let health = open_self_health(&mut browser).await;
    health.shows("The last backup failed.");
    let section = health.section("Backups").unwrap();
    assert!(section.contains("The last one failed 1 Jan 2030, 00:01 UTC, and earlier ones were kept: there is too little free space"), "{section}");
    let dashboard = browser.open("/").await;
    dashboard.shows("The last backup failed.");

    server.disk.set_available(1 << 40);
    back_up(server.data_dir(), &[]).await;
    let health = open_self_health(&mut browser).await;
    assert!(
        !health.html.contains("The last backup failed."),
        "{}",
        health.html
    );
    // It was kept, and restores.
    let other = tempfile::tempdir().unwrap();
    printed(&restore(&first, other.path()).await);
}

/// How many send to the Project of the test below at the same time, each one envelope after the other.
const SENDERS: usize = 3;

/// What one sender had answered, by the number of each envelope: when the answer came, and how long it took.
type Answered = Vec<(Instant, Duration)>;

/// Sends an Event and two Logs in each envelope until told to stop. Each Event has its number as a Tag, and each Log it
/// in its message.
async fn send_until_stopped(sdk: Sdk, sender: usize, stop: watch::Receiver<bool>) -> Answered {
    let mut answered = Vec::new();
    for number in 0.. {
        if *stop.borrow() {
            break;
        }
        let event = json!({
            "message": format!("Sender {sender}"),
            "fingerprint": [format!("Sender {sender}")],
            "tags": { "number": number },
        });
        let id = event_id(sender * 1_000_000 + number);
        let logs = [0, 1].map(|log| now_log(&format!("Sent {sender}-{number}-{log}")));
        let mut body = envelope(&id, &event);
        body += logs_envelope(&logs).split_once('\n').unwrap().1;
        let sent = Instant::now();
        assert_eq!(sdk.send(body).await.status, 200);
        answered.push((Instant::now(), sent.elapsed()));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    answered
}

/// A Log of now, by the system's clock, which the binary uses.
fn now_log(message: &str) -> serde_json::Value {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    json!({ "timestamp": now.unwrap().as_secs_f64(), "level": "info", "body": message })
}

/// The messages of all Logs that the Project with the id 1 has.
async fn all_logs(browser: &mut Browser) -> Vec<String> {
    let mut found = Vec::new();
    let mut page = browser.open("/projects/1/logs").await;
    loop {
        found.extend(page.logs().into_iter().map(|log| log.message));
        let older = page.link("Older Logs");
        let Some(older) = older.or_else(|| page.link("Search older Logs")) else {
            return found;
        };
        page = browser.open(&older).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_that_was_answered_before_a_backup_is_restored_once_and_ingest_goes_on_meanwhile() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("data");
    // Slow, so that SDKs send while it is taken: the databases alone take a few seconds.
    let warder = WARDER.start_with(&data_dir, &[("BACKUP_SPEED", "0.2")]);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);

    let (stop, stopping) = watch::channel(false);
    let senders: Vec<_> = (0..SENDERS)
        .map(|sender| tokio::spawn(send_until_stopped(sdk.clone(), sender, stopping.clone())))
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = Instant::now();
    let backup = back_up(&data_dir, &[]).await;
    let ended = Instant::now();
    assert!(
        ended - started > Duration::from_secs(1),
        "{:?}",
        ended - started
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    stop.send_replace(true);
    let mut answered = Vec::new();
    for sender in senders {
        answered.push(sender.await.unwrap());
    }
    assert!(warder.stop().status.success());

    // Ingest went on.
    for answers in &answered {
        let meanwhile = answers
            .iter()
            .filter(|(at, _)| (started..ended).contains(at));
        assert!(meanwhile.clone().count() > 5, "{answers:?}");
        let slowest = meanwhile.map(|(_, took)| *took).max().unwrap();
        assert!(slowest < Duration::from_secs(1), "{slowest:?}");
    }

    let restored = directory.path().join("restored");
    printed(&restore(&backup, &restored).await);
    let warder = WARDER.start(&restored);
    let cookies = browser.cookies.clone();
    let mut browser = Browser::at(warder.url(""), warder.url(""));
    browser.cookies = cookies;
    // What was in the Backlog is processed after the start.
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    sdk.capture(&event_id(99_999_999), &json!({ "message": "The end" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "The end").await;

    let mut expected = Vec::new();
    for (sender, answers) in answered.iter().enumerate() {
        let before = answers.iter().filter(|(at, _)| *at < started).count();
        let list = format!("/projects/1/issues?q=\"Sender {sender}\"");
        let issues = browser.open(&list).await.issues();
        let events = &issues[0].events;
        let (count, _) = events.split_once(' ').unwrap();
        let count: usize = count.parse().unwrap();
        // It has those of the first envelopes, each once: the last of them, and none after it.
        assert!(
            count >= before && count <= answers.len(),
            "{count} of {before}"
        );
        let has = async |browser: &mut Browser, number: usize| {
            let search = format!("{list}+number:{number}");
            !browser.open(&search).await.issues().is_empty()
        };
        assert!(has(&mut browser, count - 1).await, "{sender}: {count}");
        assert!(!has(&mut browser, count).await, "{sender}: {count}");
        for number in 0..count {
            for log in 0..2 {
                expected.push(format!("Sent {sender}-{number}-{log}"));
            }
        }
    }
    let mut found = all_logs(&mut browser).await;
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    // Each was counted once too.
    let page = browser.open("/projects/1/logs?range=24h").await;
    let counts = page.counts("Severity").join(" ").replace(',', "");
    assert_eq!(counts, format!("info {}", expected.len()));
    assert!(warder.stop().status.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_under_way_when_the_server_stops_leaves_nothing_behind() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("data");
    // 10 KB a second.
    let warder = WARDER.start_with(&data_dir, &[("BACKUP_SPEED", "0.01")]);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    create_project(&mut browser, "Checkout").await;
    // At that speed, the main database alone takes longer than any test waits, so the backup is still under way
    // whenever the server is told to stop.
    let main = rusqlite::Connection::open(data_dir.join("warder.sqlite3")).unwrap();
    let size = "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()";
    let size: i64 = main.query_row(size, [], |row| row.get(0)).unwrap();
    assert!(size as f64 / 10_000.0 > PATIENCE.as_secs_f64(), "{size}");
    drop(main);
    let backing_up = {
        let data_dir = data_dir.clone();
        tokio::spawn(async move { command(&data_dir, &["backup"], &[]).await })
    };
    let backups = data_dir.join("backups");
    // Once it is there, the backup has begun.
    let has_begun = || {
        let entries = fs::read_dir(&backups).into_iter().flatten().flatten();
        entries
            .into_iter()
            .any(|entry| entry.file_name().to_string_lossy().ends_with(".partial"))
    };
    soon(async {
        while !has_begun() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let stopped = warder.stop();
    assert!(stopped.status.success(), "{:#?}", stopped.log);
    let output = backing_up.await.unwrap();
    let said = refused(&output);
    assert_eq!(
        said,
        "error: the backup failed: the server stopped before it was finished\n"
    );
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    // A backup is taken by the command itself while no server runs, at the speed it is given.
    let output = command(&data_dir, &["backup"], &[("BACKUP_SPEED", "0")]).await;
    printed(&output);
    assert_eq!(backups_in(&data_dir).len(), 1);
}
