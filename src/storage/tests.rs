//! What every caller of storage relies on, and no request can show on its own.

use std::{sync::mpsc, time::Duration};

use rusqlite::{Connection, Transaction};
use tempfile::TempDir;

use super::{Envelope, Error, Storage, lock, migrations};
use crate::{Clock, ManualClock};

fn clock() -> Clock {
    ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap()).clock()
}

fn open() -> (TempDir, Storage) {
    let data_dir = tempfile::tempdir().unwrap();
    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    (data_dir, storage)
}

fn add(name: &'static str) -> impl FnOnce(&Transaction<'_>) -> Result<(), Error> {
    move |transaction| {
        let sql = "INSERT INTO organisations (name, created_at) VALUES (?1, 0)";
        transaction.execute(sql, [name])?;
        Ok(())
    }
}

fn names(transaction: &Transaction<'_>) -> Result<Vec<String>, Error> {
    let mut query = transaction.prepare("SELECT name FROM organisations ORDER BY id")?;
    let names = query.query_map([], |row| row.get(0))?;
    Ok(names.collect::<Result<_, _>>()?)
}

#[tokio::test]
async fn what_was_written_is_there_after_closing_and_opening_again() {
    let (data_dir, storage) = open();
    storage.write(add("Acme")).await.unwrap();
    assert_eq!(storage.read(names).await.unwrap(), ["Acme"]);
    storage.close().await;

    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    assert_eq!(storage.read(names).await.unwrap(), ["Acme"]);
}

#[tokio::test]
async fn a_write_that_fails_or_panics_changes_nothing_and_the_next_one_works() {
    let (_data_dir, storage) = open();

    let refused = storage.write(|transaction| {
        add("Refused")(transaction)?;
        Err::<(), _>(Error::Closed)
    });
    assert!(refused.await.is_err());

    let panicking = storage.clone();
    let panicked = tokio::spawn(async move {
        let work = |transaction: &Transaction<'_>| -> Result<(), Error> {
            add("Panicked")(transaction)?;
            panic!("as the test wants")
        };
        panicking.write(work).await
    });
    assert!(panicked.await.unwrap_err().is_panic());

    storage.write(add("Kept")).await.unwrap();
    assert_eq!(storage.read(names).await.unwrap(), ["Kept"]);
}

#[tokio::test]
async fn reads_go_on_while_the_writer_is_busy_and_see_only_what_is_committed() {
    let (_data_dir, storage) = open();
    let (release, released) = mpsc::channel::<()>();
    let (begun, has_begun) = tokio::sync::oneshot::channel();
    let writing = tokio::spawn({
        let storage = storage.clone();
        async move {
            let work = move |transaction: &Transaction<'_>| {
                add("Acme")(transaction)?;
                begun.send(()).unwrap();
                released.recv().unwrap();
                Ok::<_, Error>(())
            };
            storage.write(work).await
        }
    });
    has_begun.await.unwrap();

    assert!(storage.read(names).await.unwrap().is_empty());

    release.send(()).unwrap();
    writing.await.unwrap().unwrap();
    assert_eq!(storage.read(names).await.unwrap(), ["Acme"]);
}

#[tokio::test]
async fn a_read_cannot_write() {
    let (_data_dir, storage) = open();
    let error = storage.read(add("Acme")).await.unwrap_err();
    assert!(error.to_string().contains("readonly"), "{error}");
}

#[tokio::test]
async fn closing_finishes_what_is_queued_and_refuses_the_rest() {
    let (data_dir, storage) = open();
    let (release, released) = mpsc::channel::<()>();
    let busy = storage.write(move |_| {
        released.recv().unwrap();
        Ok::<_, Error>(())
    });
    // `join!` polls in this order, so the writes are queued before the close.
    let (busy, queued, (), ()) =
        tokio::join!(busy, storage.write(add("Queued")), storage.close(), async {
            release.send(()).unwrap()
        },);
    busy.unwrap();
    queued.unwrap();

    let late = storage.write(add("Late")).await;
    assert!(matches!(late, Err(Error::Closed)), "{late:?}");
    let late = storage.read(names).await;
    assert!(matches!(late, Err(Error::Closed)), "{late:?}");

    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    assert_eq!(storage.read(names).await.unwrap(), ["Queued"]);
}

#[test]
fn a_database_from_a_newer_version_is_refused() {
    let mut database = Connection::open_in_memory().unwrap();
    let newer = [
        migrations::Migration {
            name: "0001_a",
            sql: "CREATE TABLE a (id INTEGER)",
        },
        migrations::Migration {
            name: "0002_b",
            sql: "CREATE TABLE b (id INTEGER)",
        },
    ];
    migrations::run(&mut database, &newer, &clock()).unwrap();

    let error = migrations::run(&mut database, &newer[..1], &clock()).unwrap_err();
    assert!(
        matches!(&error, Error::UnknownMigration(name) if name == "0002_b"),
        "{error}"
    );
}

fn envelope(project_id: i64) -> Envelope {
    Envelope {
        organisation_id: 1,
        project_id,
        received_at: "2030-01-01T00:00:00Z".parse().unwrap(),
        event_id: None,
        items: b"{\"type\":\"event\"}\n{}\n".to_vec(),
    }
}

#[tokio::test]
async fn envelopes_that_wait_are_saved_together_ahead_of_other_work() {
    let (data_dir, storage) = open();
    let wal = || {
        let path = data_dir.path().join("backlog.sqlite3-wal");
        path.metadata().unwrap().len()
    };
    let before = wal();
    let (release, released) = mpsc::channel::<()>();
    let (release_next, next_released) = mpsc::channel::<()>();
    let busy = |released: mpsc::Receiver<()>| {
        storage.write(move |_| {
            // Fails the test if what should come first does not.
            released.recv_timeout(Duration::from_secs(20)).unwrap();
            Ok::<_, Error>(())
        })
    };

    // `join!` polls in this order, so that all of it waits behind the first.
    let accept_many = async || {
        let mut accepting = tokio::task::JoinSet::new();
        for project in 0..50 {
            let storage = storage.clone();
            accepting.spawn(async move { storage.accept(envelope(project)).await });
        }
        // Each gets as far as it can.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        release.send(()).unwrap();
        while let Some(accepted) = accepting.join_next().await {
            accepted.unwrap().unwrap();
        }
        // They are safe although the other work, which came first, has not ended.
        release_next.send(()).unwrap();
    };
    let (first, next, ()) = tokio::join!(busy(released), busy(next_released), accept_many());
    first.unwrap();
    next.unwrap();

    // Each transaction writes a page or more for itself.
    let pages = (wal() - before) / 4096;
    assert!(pages < 20, "{pages} pages for 50 envelopes");
    storage.arrived().await;
    let waiting = storage.waiting().await.unwrap();
    assert_eq!(waiting[0].envelope.project_id, 0);
}

#[tokio::test]
async fn an_envelope_waits_until_what_came_of_it_is_written() {
    let (data_dir, storage) = open();
    for project in [7, 8] {
        storage.accept(envelope(project)).await.unwrap();
    }
    let ids = async |storage: &Storage| {
        let waiting = storage.waiting().await.unwrap();
        waiting.iter().map(|one| one.id).collect::<Vec<_>>()
    };
    let both = ids(&storage).await;
    assert_eq!(both.len(), 2);

    let failed = storage.write_processed(both.clone(), |transaction| {
        add("Refused")(transaction)?;
        Err(Error::Closed)
    });
    assert!(failed.await.is_err());
    storage.close().await;
    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    assert_eq!(ids(&storage).await, both);

    let written = storage.write_processed(vec![both[0]], add("Acme"));
    written.await.unwrap();
    assert_eq!(ids(&storage).await, both[1..]);
    assert_eq!(storage.read(names).await.unwrap(), ["Acme"]);
}

/// Tables that hold nothing of any one Organisation's. A User is a person's
/// sign-in; their place in an Organisation is a Member.
const OF_THE_INSTALLATION: &[&str] = &["migrations", "organisations", "sessions", "users"];

#[test]
fn every_table_with_an_organisations_data_has_its_id() {
    for migrations in [migrations::MAIN, migrations::BACKLOG] {
        let mut database = Connection::open_in_memory().unwrap();
        migrations::run(&mut database, migrations, &clock()).unwrap();
        check_organisation_ids(&database);
    }
}

fn check_organisation_ids(database: &Connection) {
    let mut query = database
        .prepare(
            "SELECT name FROM pragma_table_list
            WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite_%'
            AND name NOT IN (
                SELECT tables.name FROM pragma_table_list AS tables
                JOIN pragma_table_info(tables.name) AS columns
                WHERE columns.name = 'organisation_id' AND columns.\"notnull\"
            )",
        )
        .unwrap();
    let without: Vec<String> = query
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for table in without {
        assert!(
            OF_THE_INSTALLATION.contains(&table.as_str()),
            "{table} needs `organisation_id INTEGER NOT NULL`, or a place in the list above"
        );
    }
}

/// A process that is being started has a copy of every open file for a moment.
#[test]
fn a_directory_is_free_once_let_go_of_even_if_a_new_process_still_has_a_copy_of_its_lock() {
    let data_dir = tempfile::tempdir().unwrap();
    let held = lock(data_dir.path()).unwrap();
    let _copy = held.0.try_clone().unwrap();
    assert!(matches!(lock(data_dir.path()), Err(Error::InUse(_))));
    drop(held);
    assert!(lock(data_dir.path()).is_ok());
}
