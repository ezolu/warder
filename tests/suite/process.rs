use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, SystemTime},
};

use async_compression::{brotli::EncoderParams, tokio::write::BrotliEncoder};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinSet,
};

use crate::support::{
    browser::Browser,
    generated::{Random, shop_log},
    get,
    people::{AMIRA, set_up_in},
    process::{WARDER, WarderProcess, command},
    sdk::{Sdk, create_project, envelope, event_id, log, open_until_it_shows},
    soon,
};

/// Sets Warder up, and returns the Owner's browser and the SDK of a Project.
async fn set_up(warder: &WarderProcess) -> (Browser, Sdk) {
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    let settings = create_project(&mut browser, "Checkout").await;
    (browser, Sdk::new(&settings))
}

#[tokio::test]
async fn the_server_starts_on_an_empty_directory_answers_up_and_stops_cleanly() {
    let parent = tempfile::tempdir().unwrap();
    let data_dir = parent.path().join("not/there/yet");

    let warder = WARDER.start(&data_dir);
    assert_eq!(get(warder.url("/up")).await.status(), 200);

    let exited = warder.stop();
    assert!(exited.status.success(), "{}", exited.status);
    assert_eq!(exited.logged("stopped"), 1);
}

/// The code that `warder setup-code` prints on its last line, for the server on `data_dir`.
async fn setup_code(data_dir: &Path) -> String {
    let shown = command(data_dir, &["setup-code"], &[]).await;
    assert!(shown.status.success(), "{shown:?}");
    let printed = String::from_utf8(shown.stdout).unwrap();
    printed.lines().last().unwrap().to_owned()
}

#[tokio::test]
async fn a_new_server_makes_a_setup_code_that_only_its_command_shows() {
    let data_dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    // An empty setting is none, so each makes its own.
    let none = [("SETUP_CODE", "")];
    let warder = WARDER.start_with(data_dir.path(), &none);
    let another = WARDER.start_with(other.path(), &none);
    let code = setup_code(data_dir.path()).await;
    assert_eq!(setup_code(data_dir.path()).await, code);
    assert_ne!(setup_code(other.path()).await, code);

    let mut browser = Browser::at(warder.url(""), warder.url(""));
    let setup = browser.open("/setup").await;
    assert!(!setup.html.contains(&code));
    let mut fields = AMIRA;
    fields[0].1 = &code;
    let dashboard = browser.submit(&setup, "Create Organisation", &fields).await;
    dashboard.shows_heading("Dashboard");

    // There is nothing left to set up, and so no code.
    let refused = command(data_dir.path(), &["setup-code"], &[]).await;
    assert!(!refused.status.success(), "{refused:?}");
    drop(another);
    for line in warder.stop().log {
        assert!(!line.to_string().contains(&code), "{line}");
    }
}

#[tokio::test]
async fn a_setup_code_that_could_be_guessed_is_refused() {
    let data_dir = tempfile::tempdir().unwrap();
    let refused = WARDER.start_refused(data_dir.path(), &[("SETUP_CODE", "short-code-123-!!!!")]);
    assert_eq!(refused.status.code(), Some(1));
    let error = refused.log.last().unwrap()["fields"]["error"].as_str();
    assert!(error.unwrap().contains("SETUP_CODE"), "{error:?}");
}

#[tokio::test]
async fn an_installation_key_that_is_too_short_is_refused_without_repeating_it() {
    let data_dir = tempfile::tempdir().unwrap();
    let short = "k".repeat(31);
    let refused = WARDER.start_refused(data_dir.path(), &[("SECRET_KEY_BASE", &short)]);
    assert_eq!(refused.status.code(), Some(1));
    let error = refused.log.last().unwrap()["fields"]["error"].as_str();
    assert!(error.unwrap().contains("SECRET_KEY_BASE"), "{error:?}");
    for line in refused.log {
        assert!(!line.to_string().contains(&short), "{line}");
    }

    // An empty one is none, without which it starts.
    WARDER.start_with(data_dir.path(), &[("SECRET_KEY_BASE", "")]);
}

#[tokio::test]
async fn the_server_starts_again_on_the_same_directory_and_migrates_it_once() {
    let data_dir = tempfile::tempdir().unwrap();

    let first = WARDER.start(data_dir.path()).stop();
    assert!(first.logged("migrated") > 0, "{:#?}", first.log);

    let again = WARDER.start(data_dir.path());
    assert_eq!(get(again.url("/up")).await.status(), 200);
    let again = again.stop();
    assert!(again.status.success(), "{}", again.status);
    assert_eq!(again.logged("migrated"), 0, "{:#?}", again.log);
}

#[tokio::test]
async fn the_server_starts_again_after_it_was_killed() {
    let data_dir = tempfile::tempdir().unwrap();

    let killed = WARDER.start(data_dir.path()).kill();
    assert!(!killed.status.success());
    assert_eq!(killed.logged("stopped"), 0);

    let again = WARDER.start(data_dir.path());
    assert_eq!(get(again.url("/up")).await.status(), 200);
    assert_eq!(again.stop().logged("migrated"), 0);
}

/// Each Project and day has a file of its own. Only Linux says what is open, and how much memory was used.
#[tokio::test]
async fn logs_of_many_projects_and_days_take_little_memory_and_few_open_files() {
    let data_dir = tempfile::tempdir().unwrap();
    let warder = WARDER.start(data_dir.path());
    let (mut browser, first) = set_up(&warder).await;
    let mut sdks = vec![first];
    for number in 2..=40 {
        let settings = create_project(&mut browser, &format!("Project {number}")).await;
        sdks.push(Sdk::new(&settings));
    }
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = now.unwrap().as_secs_f64();
    let mut random = Random::new(1);
    for _ in 0..3 {
        for sdk in &sdks {
            let mut logs = Vec::new();
            for days in 0..5 {
                for _ in 0..10 {
                    let at = now - f64::from(days) * 86400.0;
                    logs.push(shop_log(&mut random, at, 0.0));
                }
            }
            sdk.log(&logs).await;
        }
    }
    for number in 1..=40 {
        let logs = format!("/projects/{number}/logs");
        let shown = async {
            while browser.open(&logs).await.logs().len() < 30 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        soon(shown).await;
    }
    // Other tests can keep the disk so busy that a search does not get through 40 files in its second. Then it
    // says so, and goes on from there.
    let all = async {
        let mut page = browser.open("/logs").await;
        let mut seen = page.logs().len();
        while seen < 100 {
            page = browser.open(&page.link("Search older Logs").unwrap()).await;
            seen += page.logs().len();
        }
    };
    soon(all).await;
    let files = files(&data_dir.path().join("logs"));
    let days = files
        .keys()
        .filter(|path| path.extension().unwrap() == "sqlite3");
    assert_eq!(days.count(), 200);
    if let Some(open) = warder.open_files("/logs/") {
        // Each of 16 has two more beside it, and SQLite keeps what was read until the writer closes it.
        assert!((1..=16 * 4).contains(&open), "{open}");
    }
    if let Some(used) = warder.most_memory() {
        println!("{used} KB");
        assert!(used < 100 * 1024, "{used} KB");
    }
}

#[tokio::test]
async fn a_second_server_refuses_a_directory_in_use() {
    let data_dir = tempfile::tempdir().unwrap();
    let first = WARDER.start(data_dir.path());

    let second = WARDER.start_refused(data_dir.path(), &[]);
    assert_eq!(second.status.code(), Some(1));
    let error = second.log.last().unwrap()["fields"]["error"].as_str();
    assert!(error.unwrap().contains("in use"), "{error:?}");

    assert_eq!(get(first.url("/up")).await.status(), 200);
}

#[tokio::test]
async fn the_base_url_is_a_setting_and_a_wrong_one_is_refused() {
    let data_dir = tempfile::tempdir().unwrap();
    let base_url = [("BASE_URL", "https://example.com/warder/")];
    let warder = WARDER.start_with(data_dir.path(), &base_url);
    let dashboard = get(warder.url("/warder/")).await;
    assert_eq!(dashboard.headers()["location"], "/warder/sign-in");
    warder.stop();

    for wrong in [
        "example.com",
        "ftp://example.com",
        "https://amira:secret@example.com",
        "https://example.com/?a=b",
        "https://example.com//warder",
    ] {
        let refused = WARDER.start_refused(data_dir.path(), &[("BASE_URL", wrong)]);
        assert_eq!(refused.status.code(), Some(2), "{wrong}");
    }
}

/// ADR 0016 gives the whole process 100 MB. Only Linux says how much it used at most.
#[tokio::test]
async fn what_is_not_stored_takes_no_memory_however_much_arrives_at_once() {
    let data_dir = tempfile::tempdir().unwrap();
    let warder = WARDER.start(data_dir.path());
    let (mut browser, sdk) = set_up(&warder).await;
    let key = sdk.dsn.username();
    let attachment = "a".repeat(18 * 1024 * 1024);
    let mut unfinished = Vec::new();
    for number in 0..10 {
        let start = "{}\n{\"type\":\"attachment\"}\n";
        let event =
            format!("\n{{\"type\":\"event\"}}\n{{\"message\":\"It broke {number} times\"}}");
        let length = start.len() + attachment.len() + event.len();
        let address = sdk.address();
        let head = format!(
            "POST {}?sentry_key={key} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\
            content-length: {length}\r\n\r\n{start}",
            address.path()
        );
        let mut connection = TcpStream::connect(warder.address()).await.unwrap();
        connection.write_all(head.as_bytes()).await.unwrap();
        // Returns once the server has taken nearly all of it.
        connection.write_all(attachment.as_bytes()).await.unwrap();
        unfinished.push((connection, event));
    }
    // Less than 100 bytes each, which ask for 16 MB to be decompressed in.
    let mut body = Vec::new();
    let window = EncoderParams::default().window_size(24);
    let mut encoder = BrotliEncoder::with_params(&mut body, window);
    encoder.write_all(attachment.as_bytes()).await.unwrap();
    encoder.shutdown().await.unwrap();
    let mut stalled = Vec::new();
    for _ in 0..10 {
        let head = format!(
            "POST {}?sentry_key={key} HTTP/1.1\r\nhost: localhost\r\ncontent-encoding: br\r\n\
            content-length: {}\r\n\r\n",
            sdk.address().path(),
            body.len() + 1
        );
        let mut connection = TcpStream::connect(warder.address()).await.unwrap();
        connection.write_all(head.as_bytes()).await.unwrap();
        connection.write_all(&body).await.unwrap();
        stalled.push(connection);
    }
    for (mut connection, event) in unfinished {
        connection.write_all(event.as_bytes()).await.unwrap();
        let mut answer = String::new();
        connection.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    }
    open_until_it_shows(&mut browser, "/projects/1/issues", "10 Events").await;
    if let Some(used) = warder.most_memory() {
        assert!(used < 100 * 1024, "{used} KB");
    }
}

#[tokio::test]
async fn a_project_that_floods_warder_costs_the_others_nothing() {
    let data_dir = tempfile::tempdir().unwrap();
    let warder = WARDER.start(data_dir.path());
    let (mut browser, noisy) = set_up(&warder).await;
    let mut quiet = Vec::new();
    for _ in 0..3 {
        quiet.push(Sdk::new(&create_project(&mut browser, "Quiet").await));
    }
    // 50 at a time, each of nearly 1 MB, and nobody waits when told to.
    let more = "a".repeat(1024 * 1024 - 100);
    let large = envelope("ID", &json!({ "message": "It broke", "extra": more }));
    let mut flood = JoinSet::new();
    let (flooded, answers) = mpsc::channel();
    for sender in 0..50 {
        let (noisy, large, flooded) = (noisy.clone(), large.clone(), flooded.clone());
        flood.spawn(async move {
            for number in 0..1_000_000 {
                let id = event_id(sender * 1_000_000 + number);
                let status = noisy.send(large.replacen("ID", &id, 1)).await.status;
                flooded.send(status).unwrap();
            }
        });
    }
    let mut seen = Vec::new();
    let mut stalled = Vec::new();
    for round in 1..=10 {
        let expected = if round <= 5 { 200 } else { 429 };
        if round == 6 {
            // 17 keep all the memory that the Project can have. With one less, the rest of the flood would go on
            // through what is left. Some may wait for too long behind the flood and be refused, so there are more.
            let start = large.replacen("ID", &event_id(1), 1);
            for _ in 0..34 {
                let (noisy, start) = (noisy.clone(), start.clone());
                let stall = async move { noisy.stall("", start.as_bytes()).await };
                stalled.push(tokio::spawn(stall));
            }
        }
        let is_flooded = async {
            while !seen.contains(&expected) {
                tokio::time::sleep(Duration::from_millis(10)).await;
                seen.extend(answers.try_iter());
            }
        };
        soon(is_flooded).await;
        for (number, sdk) in quiet.iter().enumerate() {
            let event = json!({ "message": format!("It broke {round} times") });
            let issues = format!("/projects/{}/issues", number + 2);
            let shown = async {
                sdk.capture(&event_id(round), &event).await;
                open_until_it_shows(&mut browser, &issues, &format!("{round} Event")).await
            };
            let on_time = tokio::time::timeout(Duration::from_secs(5), shown).await;
            assert!(!on_time.unwrap().html.contains("Refused in the last"));
        }
    }
    flood.shutdown().await;
    seen.extend(answers.try_iter());
    assert!(seen.iter().all(|it| [200, 429].contains(it)), "{seen:?}");
}

#[tokio::test]
#[ignore = "waits for 17 seconds, so it runs at night"]
async fn an_idle_server_with_cron_monitors_and_channels_does_not_wake_and_writes_nothing() {
    let data_dir = tempfile::tempdir().unwrap();
    let warder = WARDER.start(data_dir.path());
    let (mut browser, sdk) = set_up(&warder).await;
    let event = json!({ "message": "It broke" });
    sdk.capture(&event_id(1), &event).await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    sdk.log(&[log(0.0, "Paid")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;
    // A Cron Monitor that is not due for hours, and a Channel with an Alert rule.
    let later = SystemTime::now() + Duration::from_secs(12 * 3600);
    let later = later
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        % 86_400;
    let schedule = format!("{} {} * * *", later % 3600 / 60, later / 3600);
    let check_in = json!({
        "monitor_slug": "nightly",
        "status": "ok",
        "monitor_config": { "schedule": { "type": "crontab", "value": schedule } },
    });
    sdk.check_in(&check_in).await;
    open_until_it_shows(&mut browser, "/projects/1/cron-monitors", "nightly").await;
    let page = browser.open("/projects/1/notifications").await;
    let fields = [
        ("name", "On call"),
        ("address", "https://hooks.example.com/in"),
    ];
    let added = browser.submit(&page, "Add webhook Channel", &fields).await;
    let fields = [("name", "Regressions"), ("channel-1", "on")];
    let saved = browser.submit(&added, "Save new Alert rule", &fields).await;
    saved.shows("The Alert rule was saved.");
    // Whoever looks at how it is doing, a person or a check from outside, starts nothing that goes on. Logs are shown
    // a moment before their envelope leaves the Backlog.
    let health = "/organisation/self-health";
    open_until_it_shows(&mut browser, health, "Up to date. Nothing waits.").await;
    browser.open("/").await.shows_heading("Dashboard");
    assert_eq!(get(warder.url("/up")).await.status(), 200);
    // A connection that is kept open would be closed some time later.
    drop((browser, sdk));
    // The runtime ends a thread it has not needed for 10 seconds, which is the last thing to do.
    tokio::time::sleep(Duration::from_secs(12)).await;

    let files = files(data_dir.path());
    let activity = warder.activity();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(self::files(data_dir.path()), files);
    assert_eq!(warder.activity(), activity);
}

/// Every file under `directory`, with its size and when it last changed.
fn files(directory: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let metadata = path.metadata().unwrap();
        if metadata.is_dir() {
            files.extend(self::files(&path));
        }
        files.insert(path, (metadata.len(), metadata.modified().unwrap()));
    }
    files
}
