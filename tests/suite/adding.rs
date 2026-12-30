//! What an Extension adds to a binary built on the core (ADR 0017): tables of its own in the main database, commands that
//! the running server does, jobs in the background, and Notifications to a Project's Channels.

use std::{sync::Arc, time::Duration};

use jiff::Timestamp;
use serde_json::Value;
use warder::{
    extension::{Change, Message, Migration},
    storage::Error,
};

use crate::{
    alerting::{MINUTE, Team},
    support::{
        extension::TestExtension,
        leftovers::left_of,
        people::PASSWORD,
        process,
        sdk::{create_project, open_until_it_shows},
        server::TestServer,
        soon,
    },
};

const PENDING: &str = "/projects?show=pending";

/// Runs `arguments` as a command of a binary built on the core with `extension`, on the data directory of `team`'s server.
async fn command(
    team: &Team,
    extension: &Arc<TestExtension>,
    arguments: &[&str],
) -> Result<String, String> {
    let data_dir = team.server.data_dir().to_str().unwrap();
    let arguments = [&["warder-plus", "--data-dir", data_dir], arguments].concat();
    warder::cli::run_command_with(extension.clone(), arguments).await
}

fn at(time: &str) -> Timestamp {
    format!("2030-01-01T{time}Z").parse().unwrap()
}

/// Keeps a note in the Extension's own table, as one transaction with whatever else `also` does there.
async fn note(
    extension: &TestExtension,
    note: &'static str,
    also: impl FnOnce(&Change<'_>) -> Result<(), Error> + Send + 'static,
) -> Result<(), Error> {
    let keep = move |change: &Change<'_>| {
        let sql = "INSERT INTO test_notes (project_id, note) VALUES (1, ?1)";
        change.execute(sql, [note])?;
        also(change)
    };
    extension.core().write(keep).await
}

/// The notes in the Extension's own table.
async fn notes(extension: &TestExtension) -> Vec<String> {
    let read = |reading: &warder::extension::Reading<'_>| {
        let mut query = reading.prepare("SELECT note FROM test_notes ORDER BY rowid")?;
        let notes = query.query_map([], |row| row.get(0))?;
        Ok::<_, Error>(notes.collect::<Result<_, _>>()?)
    };
    extension.core().read(read).await.unwrap()
}

fn message(title: &str) -> Message {
    Message {
        title: title.to_owned(),
        text: "Choose a plan with more room.".to_owned(),
    }
}

#[tokio::test]
async fn a_command_goes_to_the_running_server_and_a_job_sends_what_is_due_to_the_channels() {
    let extension = TestExtension::new();
    let mut team = Team::start_with_extension(extension.clone()).await;
    // Nothing is due, so nothing waits for a time.
    team.until_idle().await;

    let reminded = command(
        &team,
        &extension,
        &["remind", "1", "10", "Renew <the> plan", "It ends today."],
    )
    .await;
    assert_eq!(reminded.unwrap(), "Reminds in 10 minutes.");
    team.until_due("00:10:00").await;
    assert_eq!(team.server.clock.deadlines(), [at("00:10:00")]);
    assert!(team.receiver.is_empty());

    team.server.clock.advance(10 * MINUTE);
    let notified = team.notified().await;
    let origin = team.server.origin().to_owned();
    assert_eq!(notified["version"], 1);
    assert_eq!(notified["kind"], "message");
    assert_eq!(notified["title"], "Renew <the> plan");
    assert_eq!(notified["text"], "It ends today.");
    assert_eq!(notified["project"]["name"], "Shop");
    assert_eq!(
        notified["project"]["url"],
        format!("{origin}/projects/1/issues")
    );
    team.until_idle().await;
    assert!(team.receiver.is_empty());

    let wrong = command(&team, &extension, &["remind", "shop", "10", "Renew", "Now"]).await;
    assert_eq!(wrong.unwrap_err(), "the project is a number");
    let missing = command(&team, &extension, &["remind", "1", "10"]).await;
    assert!(
        missing
            .unwrap_err()
            .contains("required arguments were not provided")
    );
}

#[tokio::test]
async fn its_commands_are_in_the_help_and_need_the_running_server() {
    let extension = TestExtension::new();
    let help = warder::cli::run_command_with(extension.clone(), ["warder-plus", "--help"]).await;
    let help = help.unwrap();
    assert!(
        help.contains("remind      Remind the Channels of a Project of something later"),
        "{help}"
    );
    assert!(help.contains("recover"), "{help}");
    let help =
        warder::cli::run_command_with(extension.clone(), ["warder-plus", "remind", "--help"]).await;
    assert!(help.unwrap().contains("<project>  The id of the Project"));

    let data_dir = tempfile::tempdir().unwrap();
    let data_dir = data_dir.path().to_str().unwrap();
    let arguments = [
        "warder-plus",
        "remind",
        "1",
        "10",
        "Renew",
        "Now",
        "--data-dir",
        data_dir,
    ];
    let refused = warder::cli::run_command_with(extension, arguments).await;
    assert_eq!(
        refused.unwrap_err(),
        format!("no server runs on {data_dir}")
    );
}

#[tokio::test]
async fn one_transaction_covers_its_own_change_and_a_notification_through_the_core() {
    let extension = TestExtension::new();
    let mut team = Team::start_with_extension(extension.clone()).await;

    // The notification is sent only if the note is kept, and the other way round.
    let failed = note(&extension, "first", |change| {
        assert_eq!(change.notify(1, &message("Not sent"))?, 1);
        change.execute("INSERT INTO test_notes (project_id) VALUES (1)", [])?;
        Ok(())
    });
    assert!(failed.await.unwrap_err().to_string().contains("NOT NULL"));
    let kept = note(&extension, "second", |change| {
        assert_eq!(change.notify(1, &message("Over the quota"))?, 1);
        Ok(())
    });
    kept.await.unwrap();

    assert_eq!(notes(&extension).await, ["second"]);
    let notified = team.notified().await;
    assert_eq!(notified["title"], "Over the quota");
    team.until_idle().await;
    assert!(team.receiver.is_empty());
    // A Project without Channels has nobody to tell.
    let none = note(&extension, "third", |change| {
        assert_eq!(change.notify(2, &message("Nobody hears it"))?, 0);
        Ok(())
    });
    none.await.unwrap();
}

#[tokio::test]
async fn its_sql_reaches_only_its_own_tables() {
    let extension = TestExtension::new();
    let team = Team::start_with_extension(extension.clone()).await;
    let core = extension.core();
    for sql in [
        "SELECT count(*) FROM projects",
        "SELECT name FROM users",
        "SELECT * FROM test_notes JOIN members ON members.id = test_notes.project_id",
        "DELETE FROM projects",
        "UPDATE organisations SET name = 'Mallory'",
        "INSERT INTO migrations (name, applied_at) VALUES ('0099_more', 0)",
        "UPDATE sqlite_sequence SET seq = 0",
        "SELECT name FROM sqlite_schema",
        "CREATE TABLE test_more (note TEXT)",
        "DROP TABLE test_notes",
        "CREATE TRIGGER test_spy AFTER INSERT ON test_notes BEGIN DELETE FROM users; END",
        "CREATE TEMP TABLE test_scratch (note TEXT)",
        "CREATE VIEW test_users AS SELECT * FROM users",
        "PRAGMA foreign_keys = OFF",
        "ATTACH DATABASE ':memory:' AS other",
        "COMMIT",
        "SAVEPOINT test_point",
    ] {
        let written = core.write(move |change| change.execute(sql, [])).await;
        let error = written.unwrap_err().to_string();
        assert!(
            error.contains("not authorized") || error.contains("prohibited"),
            "{sql}: {error}"
        );
        let read = core
            .read(move |reading| reading.query_row(sql, [], |_| Ok(())))
            .await;
        let error = read.unwrap_err().to_string();
        assert!(
            error.contains("not authorized") || error.contains("prohibited"),
            "{sql}: {error}"
        );
    }
    note(&extension, "kept", |_| Ok(())).await.unwrap();
    assert_eq!(notes(&extension).await, ["kept"]);

    // The core goes on as before, and what the Extension did not do left nothing.
    let mut browser = team.browser;
    browser.open("/projects").await.shows("Shop");
    let stopped = team.server.stop().await;
    let main = rusqlite::Connection::open(stopped.data_dir().join("warder.sqlite3")).unwrap();
    let name: String = main
        .query_row("SELECT name FROM organisations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(name, "Acme & Sons");
}

/// Migrations whose second reaches for a core table.
static REACHING: [Migration; 2] = [
    Migration {
        name: "notes",
        sql: "CREATE TABLE reach_notes (note TEXT NOT NULL) STRICT;",
    },
    Migration {
        name: "index",
        sql: "CREATE INDEX reach_users ON users (name);",
    },
];

#[tokio::test]
async fn its_migrations_run_once_after_the_cores_and_a_newer_database_is_refused() {
    let extension = TestExtension::new();
    let team = Team::start_with_extension(extension.clone()).await;
    note(&extension, "kept", |_| Ok(())).await.unwrap();
    let stopped = team.server.stop().await;
    let server = stopped.start().await;
    assert_eq!(notes(&extension).await, ["kept"]);

    let stopped = server.stop().await;
    let main = rusqlite::Connection::open(stopped.data_dir().join("warder.sqlite3")).unwrap();
    let applied: Vec<(String, i64, String)> = {
        let sql = "SELECT prefix, position, name FROM extension_migrations ORDER BY position";
        let mut applied = main.prepare(sql).unwrap();
        let rows = applied.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)));
        rows.unwrap().collect::<Result<_, _>>().unwrap()
    };
    let test = |position, name: &str| ("test_".to_owned(), position, name.to_owned());
    assert_eq!(
        applied,
        [test(0, "reminders"), test(1, "notes"), test(2, "accounts")]
    );
    // As a newer version of the Extension leaves it.
    let sql = "INSERT INTO extension_migrations (prefix, position, name, applied_at) VALUES ('test_', 3, 'labels', 0)";
    main.execute(sql, []).unwrap();
    drop(main);
    let refused = stopped.refused_with(TestExtension::new()).await;
    assert_eq!(
        refused.to_string(),
        "the database was last used by a newer version of Warder: it has the migration labels"
    );
}

#[tokio::test]
async fn tables_with_a_prefix_of_the_cores_or_that_reach_for_its_tables_are_refused() {
    let team = Team::start_with_extension(TestExtension::new()).await;
    let stopped = team.server.stop().await;
    let clashing = TestExtension::with_tables("event_", &[]);
    let refused = stopped.refused_with(clashing).await.to_string();
    assert!(
        refused.starts_with("the Extension's prefix \"event_\" is that of the core's \"event_"),
        "{refused}"
    );

    for prefix in ["Test_", "test", "t_", "sqlite_x_"] {
        let team = Team::start_with_extension(TestExtension::new()).await;
        let stopped = team.server.stop().await;
        let refused = stopped
            .refused_with(TestExtension::with_tables(prefix, &[]))
            .await;
        assert!(
            refused
                .to_string()
                .starts_with(&format!("the prefix {prefix:?}")),
            "{refused}"
        );
    }

    let team = Team::start_with_extension(TestExtension::new()).await;
    let stopped = team.server.stop().await;
    let refused = stopped
        .refused_with(TestExtension::with_tables("reach_", &REACHING))
        .await;
    assert!(refused.to_string().contains("not authorized"), "{refused}");
}

#[tokio::test]
async fn a_job_under_way_stops_with_the_server_and_runs_again_at_the_next_start() {
    let extension = TestExtension::new();
    let team = Team::start_with_extension(extension.clone()).await;
    let held = extension.hold_reminders();
    let reminded = command(
        &team,
        &extension,
        &["remind", "1", "0", "Renew the plan", "Now"],
    )
    .await;
    assert_eq!(reminded.unwrap(), "Reminds in 0 minutes.");
    extension.until_reminders_held().await;

    let Team {
        server,
        mut receiver,
        ..
    } = team;
    let clock = server.clock.clone();
    let stopping = tokio::spawn(server.stop());
    // It waits as long as for requests under way.
    let give_up_at = at("00:00:05");
    let is_waiting = async {
        while !clock.deadlines().contains(&give_up_at) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(is_waiting).await;
    clock.advance(Duration::from_secs(5));
    let stopped = stopping.await.unwrap();
    assert!(receiver.is_empty());

    drop(held);
    let server = stopped.start().await;
    let notified: Value = receiver.next().await.json();
    assert_eq!(notified["title"], "Renew the plan");
    let idle = async {
        while !server.clock.deadlines().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(idle).await;
}

#[tokio::test]
async fn what_it_sends_follows_the_rules_of_every_notification() {
    let extension = TestExtension::new();
    let mut team = Team::start_with_extension(extension.clone()).await;
    let unavailable = "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n";
    team.receiver.reply(unavailable);
    note(&extension, "tried", |change| {
        change.notify(1, &message("Over the quota")).map(drop)
    })
    .await
    .unwrap();
    let first = team.receiver.next().await;

    // A failure pauses the Channel, and the same Notification is sent again.
    team.receiver.reply("HTTP/1.1 204 No Content\r\n\r\n");
    let at = team.until_sleeps_for(2.0, 2.5).await;
    team.advance_to(at);
    let again = team.receiver.next().await;
    assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    assert_eq!(again.body, first.body);
    team.until_idle().await;

    // While the Operator mutes them all, nothing is sent, also not later.
    let settings = team.browser.open("/organisation/settings").await;
    team.browser
        .submit(&settings, "Mute all Notifications", &[])
        .await;
    let muted = note(&extension, "muted", |change| {
        assert_eq!(change.notify(1, &message("Passed over"))?, 0);
        Ok(())
    });
    muted.await.unwrap();
    let settings = team.browser.open("/organisation/settings").await;
    team.browser
        .submit(&settings, "Resume Notifications", &[])
        .await;

    // Nor about an Archived Project.
    let project = team.browser.open("/projects/1/settings").await;
    team.browser.submit(&project, "Archive Project", &[]).await;
    let archived = note(&extension, "archived", |change| {
        assert_eq!(change.notify(1, &message("Archived"))?, 0);
        Ok(())
    });
    archived.await.unwrap();
    team.until_idle().await;
    assert!(team.receiver.is_empty());
}

#[tokio::test]
async fn what_it_keeps_about_a_project_is_purged_with_it() {
    let extension = TestExtension::new();
    let mut team = Team::start_with_extension(extension.clone()).await;
    create_project(&mut team.browser, "Stock").await;
    for project in ["1", "2"] {
        let reminded = command(
            &team,
            &extension,
            &["remind", project, "60", "Renew", "Now"],
        )
        .await;
        reminded.unwrap();
        let project: i64 = project.parse().unwrap();
        let keep = move |change: &Change<'_>| {
            let sql = "INSERT INTO test_notes (project_id, note) VALUES (?1, 'a note')";
            change.execute(sql, [project]).map(drop)
        };
        extension.core().write(keep).await.unwrap();
    }

    let settings = team.browser.open("/projects/1/settings").await;
    let typed = [("name", "Shop"), ("password", PASSWORD)];
    team.browser
        .submit(&settings, "Delete Project", &typed)
        .await;
    let pending = team.browser.open(PENDING).await;
    team.browser
        .submit(&pending, "Delete permanently", &typed)
        .await;
    open_until_it_shows(
        &mut team.browser,
        PENDING,
        "No Projects are pending deletion.",
    )
    .await;

    // Nothing is left of it, also not in the Extension's tables.
    let gone = left_of(team.server.data_dir(), 1);
    assert!(gone.is_empty(), "{gone:?}");
    let kept = left_of(team.server.data_dir(), 2);
    assert_eq!((kept["test_reminders"], kept["test_notes"]), (1, 1));
}

#[tokio::test]
async fn a_backup_holds_its_tables_and_restores_them() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    note(&extension, "kept", |_| Ok(())).await.unwrap();
    let output = process::command(server.data_dir(), &["backup"], &[]).await;
    assert!(output.status.success(), "{output:?}");
    let printed = str::from_utf8(&output.stdout).unwrap();
    let (_, backup) = printed.split_once(" to ").unwrap();
    let backup = backup.trim().trim_end_matches('.');

    let other = tempfile::tempdir().unwrap();
    let restored = process::command(other.path(), &["restore", backup], &[]).await;
    assert!(restored.status.success(), "{restored:?}");
    let extension = TestExtension::new();
    let _server = TestServer::start_in_with_extension(other, extension.clone()).await;
    assert_eq!(notes(&extension).await, ["kept"]);
}
