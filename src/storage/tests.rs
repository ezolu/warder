//! What every caller of storage relies on, and no request can show on its own.

use std::{collections::BTreeSet, fs, sync::mpsc, time::Duration};

use rusqlite::{Connection, Transaction};
use tempfile::TempDir;

use super::{
    Envelope, EnvelopeRoom, Error, Failed, Queue, Storage, Waiting, backlog, lock, migrations,
};
use crate::{
    Clock, ManualClock,
    room::{Patience, Room, Sender, Sharing},
};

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
async fn a_write_waits_while_another_connection_writes_and_then_succeeds() {
    let (data_dir, storage) = open();
    let other = Connection::open(data_dir.path().join("warder.sqlite3")).unwrap();
    other
        .execute_batch(
            "BEGIN IMMEDIATE;
            INSERT INTO organisations (name, created_at) VALUES ('First', 0);",
        )
        .unwrap();
    let writing = tokio::spawn({
        let storage = storage.clone();
        // Like most work, it reads before it writes.
        async move {
            let work = |transaction: &Transaction<'_>| {
                let before = names(transaction)?;
                add("Second")(transaction)?;
                Ok::<_, Error>(before)
            };
            storage.write(work).await
        }
    });
    // Long enough for the write to try, and well within its busy timeout.
    #[expect(clippy::disallowed_methods, reason = "SQLite waits in real time")]
    tokio::time::sleep(Duration::from_millis(200)).await;
    other.execute_batch("COMMIT").unwrap();

    assert_eq!(writing.await.unwrap().unwrap(), ["First"]);
    assert_eq!(storage.read(names).await.unwrap(), ["First", "Second"]);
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

/// Where the envelopes in these tests wait. Those of the other queue have the same code.
const QUEUE: Queue = Queue::EventsAndLogs;

fn envelope(project_id: i64) -> Envelope {
    Envelope {
        queue: QUEUE,
        organisation_id: 1,
        project_id,
        received_at: "2030-01-01T00:00:00Z".parse().unwrap(),
        event_id: None,
        items: b"{\"type\":\"event\"}\n{}\n".to_vec(),
        log_bytes: 0,
    }
}

/// Saves the envelope once there is room for it, as ingest does.
async fn accept(storage: &Storage, envelope: Envelope) -> Result<(), Error> {
    let sender = Sender {
        organisation_id: envelope.organisation_id,
        project_id: envelope.project_id,
    };
    let mut room = EnvelopeRoom {
        memory: Room::new(0, Sharing::Projects).hold(sender),
        backlog: storage.backlog_room(QUEUE).hold(sender),
        arrival: None,
    };
    let mut patience = Patience::new(clock());
    let grown = room.backlog.grow(envelope.size(), &mut patience);
    grown.await.unwrap();
    storage.accept(envelope, room).await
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
            accepting.spawn(async move { accept(&storage, envelope(project)).await });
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
    let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
    assert_eq!(waiting[0].sender.project_id, 0);
}

#[tokio::test]
async fn an_envelope_waits_until_what_came_of_it_is_written() {
    let (data_dir, storage) = open();
    for project in [7, 8] {
        accept(&storage, envelope(project)).await.unwrap();
    }
    let ids = async |storage: &Storage| {
        let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
        waiting.iter().map(|one| one.id).collect::<Vec<_>>()
    };
    let both = ids(&storage).await;
    assert_eq!(both.len(), 2);

    let fail = |transaction: &Transaction<'_>| {
        add("Refused")(transaction)?;
        Err::<(), _>(Error::Closed)
    };
    let failed = storage.write_processed(both.clone(), fail, |()| {});
    assert!(failed.await.is_err());
    storage.close().await;
    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    assert_eq!(ids(&storage).await, both);

    let written = storage.write_processed(vec![both[0]], add("Acme"), |()| {});
    written.await.unwrap();
    assert_eq!(ids(&storage).await, both[1..]);
    assert_eq!(storage.read(names).await.unwrap(), ["Acme"]);
}

#[tokio::test]
async fn what_leaves_the_backlog_is_kept_only_while_an_update_is_under_way() {
    let (data_dir, storage) = open();
    let kept = || {
        let backlog = Connection::open(data_dir.path().join("backlog.sqlite3")).unwrap();
        let sql = "SELECT id FROM kept_while_updating ORDER BY id";
        let mut query = backlog.prepare(sql).unwrap();
        let ids = query.query_map([], |row| row.get(0)).unwrap();
        ids.collect::<Result<Vec<i64>, _>>().unwrap()
    };
    let process_next = async |storage: &Storage| {
        accept(storage, envelope(7)).await.unwrap();
        let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
        let id = waiting[0].id;
        let written = storage.write_processed(vec![id], add("Acme"), |()| {});
        written.await.unwrap();
        id
    };
    process_next(&storage).await;
    assert!(kept().is_empty());

    let updating = data_dir.path().join(backlog::UPDATING);
    fs::write(&updating, "").unwrap();
    let first = process_next(&storage).await;
    assert_eq!(kept(), [first]);
    // Also after a restart, as the new version starts.
    storage.close().await;
    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    let second = process_next(&storage).await;
    assert_eq!(kept(), [first, second]);

    // Once the update is done, what was kept goes with the next envelope that leaves, or at the next start.
    fs::remove_file(&updating).unwrap();
    process_next(&storage).await;
    assert!(kept().is_empty());
    fs::write(&updating, "").unwrap();
    let third = process_next(&storage).await;
    storage.close().await;
    assert_eq!(kept(), [third]);
    fs::remove_file(&updating).unwrap();
    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    assert!(kept().is_empty());
    storage.close().await;
}

#[tokio::test]
async fn an_envelope_that_is_set_aside_gives_back_its_room() {
    let (data_dir, storage) = open();
    accept(&storage, envelope(7)).await.unwrap();
    let Waiting { id, sender, .. } = storage
        .waiting(QUEUE, BTreeSet::new())
        .await
        .unwrap()
        .remove(0);
    let other = Sender {
        organisation_id: 1,
        project_id: 8,
    };
    // There is room for this only if nothing else has any. Until then it waits, as time stands still.
    let mut all = storage.backlog_room(QUEUE).hold(other);
    let mut patience = Patience::new(clock());
    let all = all.grow(backlog::SIZE, &mut patience);
    let mut all = std::pin::pin!(all);
    for expected in [Failed::TryAgain, Failed::TryAgain] {
        assert_eq!(fail(&storage, id, sender).await, expected);
        tokio::select! {
            biased;
            _ = &mut all => panic!("it has no room any more"),
            () = std::future::ready(()) => {}
        }
    }
    assert!(matches!(
        fail(&storage, id, sender).await,
        Failed::SetAside(_)
    ));
    all.await.unwrap();
    storage.close().await;

    let storage = Storage::open(data_dir.path(), &clock()).unwrap();
    let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
    assert!(waiting.is_empty(), "{waiting:?}");
    let mut all = storage.backlog_room(QUEUE).hold(other);
    let mut patience = Patience::new(clock());
    tokio::select! {
        biased;
        grown = all.grow(backlog::SIZE, &mut patience) => grown.unwrap(),
        () = std::future::ready(()) => panic!("it takes room again"),
    }
}

async fn fail(storage: &Storage, id: i64, sender: Sender) -> Failed {
    let failed = storage.count_failure(id, sender, "as the test wants".to_owned(), clock().now());
    failed.await.unwrap()
}

#[tokio::test]
async fn at_most_10_mb_are_set_aside_and_the_oldest_go_first() {
    let (data_dir, storage) = open();
    // The last is small, and goes no earlier for that.
    let sizes = [1000, 3_000_000, 4_000_000, 5_000_000, 1_000_000, 1000];
    for (project, size) in (1..).zip(sizes) {
        let mut envelope = envelope(project);
        envelope.items = vec![b'a'; size];
        accept(&storage, envelope).await.unwrap();
        let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
        let Waiting { id, sender, .. } = waiting[0];
        for _ in 0..3 {
            fail(&storage, id, sender).await;
        }
    }
    let backlog = Connection::open(data_dir.path().join("backlog.sqlite3")).unwrap();
    let sql = "SELECT project_id FROM set_aside ORDER BY id";
    let mut query = backlog.prepare(sql).unwrap();
    let kept = query.query_map([], |row| row.get(0)).unwrap();
    let kept: Vec<i64> = kept.collect::<Result<_, _>>().unwrap();
    assert_eq!(kept, [3, 4, 5, 6]);
}

#[tokio::test]
async fn a_full_disk_is_told_apart_from_data_that_cannot_be_stored() {
    let (_data_dir, storage) = open();
    let full = storage.write(|transaction| {
        transaction.pragma_update(None, "max_page_count", 1)?;
        transaction.execute_batch(
            "CREATE TABLE large (a BLOB); INSERT INTO large VALUES (zeroblob(1000000))",
        )?;
        Ok::<_, Error>(())
    });
    let full = full.await.unwrap_err();
    assert!(full.to_string().contains("full"), "{full}");
    assert!(!full.is_of_the_data());

    let refused = storage.write(|transaction| {
        let sql = "INSERT INTO organisations (name, created_at) VALUES (NULL, 0)";
        Ok::<_, Error>(transaction.execute(sql, []).map(drop)?)
    });
    assert!(refused.await.unwrap_err().is_of_the_data());
}

/// Every page of the file in turn but the first, without which it is no database.
#[tokio::test]
async fn a_damaged_backlog_opens_with_what_can_still_be_read() {
    const PAGE: usize = 4096;
    let (data_dir, storage) = open();
    let count = 60;
    for number in 0..count {
        let mut envelope = envelope(number % 3);
        // Some share a page, and some take many.
        envelope.items = vec![b'a'; if number % 10 == 0 { 20_000 } else { 500 }];
        accept(&storage, envelope).await.unwrap();
    }
    for project_id in 0..2 {
        let sender = Sender {
            organisation_id: 1,
            project_id,
        };
        let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
        let first = waiting.iter().find(|one| one.sender == sender).unwrap();
        for _ in 0..3 {
            fail(&storage, first.id, sender).await;
        }
    }
    storage.close().await;
    let path = data_dir.path().join("backlog.sqlite3");
    let whole = fs::read(&path).unwrap();
    let pages = whole.len() / PAGE;
    assert!(pages > 30, "{pages}");
    let mut lost_by_page = Vec::new();
    for page in 1..pages {
        for damage in [0, 0xff] {
            let mut damaged = whole.clone();
            damaged[page * PAGE..][..PAGE].fill(damage);
            fs::write(&path, damaged).unwrap();
            // It can be used as before, also after the next start.
            let mut ids = BTreeSet::new();
            for start in 0..2 {
                let storage = Storage::open(data_dir.path(), &clock()).unwrap();
                accept(&storage, envelope(5)).await.unwrap();
                loop {
                    let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
                    if waiting.is_empty() {
                        break;
                    }
                    let all: Vec<_> = waiting.iter().map(|it| it.id).collect();
                    for one in waiting {
                        let size = one.envelope.unwrap().items.len();
                        assert!([20_000, 500, envelope(5).items.len()].contains(&size));
                        assert!(ids.insert((start, one.id)));
                    }
                    let written = storage.write_processed(all, |_| Ok::<_, Error>(()), |()| {});
                    written.await.unwrap();
                }
                storage.close().await;
            }
            // Two were set aside, and two were added.
            let lost = count as usize - ids.len();
            lost_by_page.push(lost);
            let damaged_path = data_dir.path().join("backlog.damaged");
            if let Ok(kept) = fs::read(&damaged_path) {
                assert!(kept[page * PAGE..][..PAGE].iter().all(|it| *it == damage));
                fs::remove_file(damaged_path).unwrap();
            } else {
                // Nothing was on the page, or only a part of someone's text.
                assert_eq!(lost, 0);
            }
        }
    }
    // Nothing leads to the envelopes without the page at the top of their table. Any other has a few.
    lost_by_page.sort_unstable();
    let (others, top) = lost_by_page.split_at(lost_by_page.len() - 2);
    assert_eq!(top, [58, 58]);
    assert!((1..=8).contains(others.last().unwrap()), "{others:?}");
}

/// No server holds more than one Organisation yet.
#[tokio::test]
async fn projects_that_are_paused_have_no_turn_however_many_there_are() {
    let (_data_dir, storage) = open();
    let mut paused = BTreeSet::new();
    for number in 0..50 {
        let mut envelope = envelope(number);
        envelope.organisation_id = number / 2 * (number % 4);
        paused.insert(Sender {
            organisation_id: envelope.organisation_id,
            project_id: number,
        });
        accept(&storage, envelope).await.unwrap();
    }
    let last = Sender {
        organisation_id: 1000,
        project_id: 1000,
    };
    let mut envelope = envelope(last.project_id);
    envelope.organisation_id = last.organisation_id;
    accept(&storage, envelope).await.unwrap();
    for _ in 0..2 {
        let waiting = storage.waiting(QUEUE, paused.clone()).await.unwrap();
        let senders: Vec<_> = waiting.iter().map(|it| it.sender).collect();
        assert_eq!(senders, [last]);
    }
    let (first, rest) = (paused.pop_first().unwrap(), paused);
    let waiting = storage.waiting(QUEUE, rest).await.unwrap();
    let senders: BTreeSet<_> = waiting.iter().map(|it| it.sender).collect();
    assert_eq!(senders, BTreeSet::from([first, last]));
}

/// No server holds more than one Organisation yet.
#[tokio::test]
async fn organisations_take_turns_and_so_do_the_projects_of_each() {
    let (_data_dir, storage) = open();
    let of = |organisation_id, project_id| Envelope {
        organisation_id,
        ..envelope(project_id)
    };
    for (organisation, project, count) in [(1, 11, 100), (1, 12, 2), (2, 21, 2), (2, 22, 1)] {
        for _ in 0..count {
            accept(&storage, of(organisation, project)).await.unwrap();
        }
    }
    let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
    let projects: Vec<_> = waiting.iter().map(|it| it.sender.project_id).collect();
    assert_eq!(projects[..9], [11, 21, 12, 22, 11, 21, 12, 11, 11]);
    assert!(projects[9..].iter().all(|project| *project == 11));
    let noisy = waiting.iter().filter(|it| it.sender.project_id == 11);
    let noisy: Vec<_> = noisy.map(|it| it.id).collect();
    // None is left out, from the one on that was saved before all others.
    assert_eq!(Some(noisy[0]), waiting.iter().map(|it| it.id).min());
    assert_eq!(noisy, (noisy[0]..).take(noisy.len()).collect::<Vec<_>>());
}

#[tokio::test]
async fn whoever_had_no_turn_comes_next() {
    for by_organisation in [true, false] {
        let (_data_dir, storage) = open();
        for number in (0..40).chain(0..40) {
            let mut envelope = envelope(number);
            if by_organisation {
                envelope.organisation_id = number;
            }
            accept(&storage, envelope).await.unwrap();
        }
        let mut turns = Vec::new();
        while turns.len() < 80 {
            let waiting = storage.waiting(QUEUE, BTreeSet::new()).await.unwrap();
            turns.extend(waiting.iter().map(|it| it.sender.project_id));
            let ids = waiting.iter().map(|it| it.id).collect();
            let written = storage.write_processed(ids, |_| Ok::<_, Error>(()), |()| {});
            written.await.unwrap();
        }
        assert_eq!(turns, (0..40).chain(0..40).collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn other_work_does_not_wait_until_all_envelopes_are_saved() {
    let (data_dir, storage) = open();
    let (release, released) = mpsc::channel::<()>();
    let (begun, has_begun) = tokio::sync::oneshot::channel();
    let busy = storage.write(move |_| {
        begun.send(()).unwrap();
        released.recv().unwrap();
        Ok::<_, Error>(())
    });
    // As much as is saved together.
    let accept = |project| {
        let mut envelope = envelope(project);
        envelope.items = vec![b'a'; 4 * 1024 * 1024];
        accept(&storage, envelope)
    };
    let path = data_dir.path().join("backlog.sqlite3");
    let count_saved = storage.write(move |_| {
        let backlog = Connection::open(path)?;
        let sql = "SELECT count(*) FROM envelopes";
        Ok::<i64, Error>(backlog.query_row(sql, [], |row| row.get(0))?)
    });
    let queue = async {
        has_begun.await.unwrap();
        // `join!` polls in this order, so that the work comes after the envelopes.
        tokio::join!(accept(1), accept(2), accept(3), count_saved, async {
            release.send(()).unwrap()
        })
    };
    let (_, (first, second, third, saved, ())) = tokio::join!(busy, queue);
    assert_eq!(saved.unwrap(), 1);
    for accepted in [first, second, third] {
        accepted.unwrap();
    }
}

/// Tables that hold nothing of any one Organisation's. A User is a person's
/// sign-in; their place in an Organisation is a Member.
const OF_THE_INSTALLATION: &[&str] = &[
    "acme_accounts",
    "address_changes",
    "backups",
    "certificates",
    // Receivers, which Channels of any Organisation can share.
    "destinations",
    "downtimes",
    // An Extension's, each of an Organisation or of a User alone.
    "emails_due",
    "extension_migrations",
    "keeping",
    "listening",
    "log_disk_cap_reached",
    "migrations",
    "notifying",
    "organisations",
    "password_links",
    "recovery_codes",
    "sessions",
    // The mail server that an Operator set.
    "smtp",
    "two_factor",
    "users",
];

#[test]
fn events_from_before_they_could_be_searched_are_kept() {
    let mut main = Connection::open_in_memory().unwrap();
    main.pragma_update(None, "foreign_keys", true).unwrap();
    let before = migrations::MAIN
        .iter()
        .position(|it| it.name == "0011_finding_issues");
    migrations::run(&mut main, &migrations::MAIN[..before.unwrap()], &clock()).unwrap();
    let fill = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
        INSERT INTO projects (id, organisation_id, name, created_at) VALUES (1, 1, 'Shop', 0);
        INSERT INTO issues VALUES (4, 1, 1, 'Not paid', 2, 10, 30), (5, 1, 1, 'Closed', 1, 20, 20);
        INSERT INTO events VALUES
            (7, 1, 1, 4, x'01', 30, 30, '1.0', 'staging', NULL, NULL, 'a'),
            (8, 1, 1, 5, x'02', 20, 30, '1.1', NULL, NULL, NULL, 'b'),
            (9, 1, 1, 4, x'03', 10, 30, '1.0', 'production', x'04', x'05', 'c');
        INSERT INTO event_tags VALUES (7, 'region', 'eu', 1), (9, 'region', 'us', 1);";
    main.execute_batch(fill).unwrap();
    migrations::run(&mut main, migrations::MAIN, &clock()).unwrap();

    let read = |sql: &str| {
        let mut query = main.prepare(sql).unwrap();
        let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap().join(" ")
    };
    let events = "SELECT concat_ws('-', id, issue_id, number, hex(event_id), happened_at, release,
        environment, payload) FROM events ORDER BY id";
    let expected = "7-4-1-01-30-1.0-staging-a 8-5-1-02-20-1.1-b 9-4-2-03-10-1.0-production-c";
    assert_eq!(read(events), expected);
    let tags = "SELECT concat_ws('-', event, key, value) FROM event_tags";
    assert_eq!(read(tags), "7-region-eu 9-region-us");
    let issues = "SELECT concat_ws('-', id, state, first_event, last_event) FROM issues";
    assert_eq!(read(issues), "4-open-7-9 5-open-8-8");
    let names = "SELECT name FROM event_names ORDER BY kind, id";
    assert_eq!(read(names), "staging production");
    assert_eq!(read("SELECT name FROM releases ORDER BY id"), "1.0 1.1");
    let found = "SELECT concat(rowid >> 32) FROM event_index WHERE event_index MATCH 'words : paid AND tags : p1'";
    assert_eq!(read(found), "4");
    assert_eq!(read("SELECT \"table\" FROM pragma_foreign_key_check"), "");
    let next =
        "INSERT INTO events (organisation_id, project_id, issue_id, number, event_id, happened_at,
        received_at, payload) VALUES (1, 1, 5, 2, x'06', 0, 0, 'd') RETURNING concat(id)";
    assert_eq!(read(next), "10");
}

#[test]
fn releases_from_before_they_had_an_order_get_one_and_issues_a_history() {
    let mut main = Connection::open_in_memory().unwrap();
    let before = migrations::MAIN
        .iter()
        .position(|it| it.name == "0014_issue_lifecycle");
    migrations::run(&mut main, &migrations::MAIN[..before.unwrap()], &clock()).unwrap();
    let fill = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
        INSERT INTO projects (id, organisation_id, name, created_at)
        VALUES (1, 1, 'Shop', 0), (2, 1, 'Till', 0);
        INSERT INTO event_names (organisation_id, project_id, kind, name) VALUES
            (1, 1, 'release', '1.10.0'), (1, 2, 'release', 'red'), (1, 1, 'release', '1.9.0'),
            (1, 1, 'environment', 'test'), (1, 1, 'release', 'blue'), (1, 2, 'release', '3.0.0'),
            (1, 1, 'release', 'amber'), (1, 1, 'release', '1.0.0'), (1, 1, 'release', '1.0.0-rc.1');
        INSERT INTO issues (id, organisation_id, project_id, title, event_count, first_seen_at, last_seen_at,
            first_event)
        VALUES (4, 1, 1, 'Not paid', 1, 10, 20, 8), (5, 1, 1, 'Closed', 1, 30, 30, 7);
        INSERT INTO events (id, organisation_id, project_id, issue_id, number, event_id, happened_at,
            received_at, release, payload)
        VALUES (8, 1, 1, 4, 1, x'01', 10, 10, 'blue', '');";
    main.execute_batch(fill).unwrap();
    migrations::run(&mut main, migrations::MAIN, &clock()).unwrap();

    let read = |sql: &str| {
        let mut query = main.prepare(sql).unwrap();
        let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap().join(" ")
    };
    let releases = |project| {
        let sql = "SELECT concat(epoch, ':', name) FROM releases WHERE project_id =";
        read(&format!("{sql} {project} ORDER BY epoch, precedence, id"))
    };
    assert_eq!(
        releases(1),
        "0:1.9.0 0:1.10.0 1:blue 1:amber 2:1.0.0-rc.1 2:1.0.0"
    );
    assert_eq!(releases(2), "0:red 1:3.0.0");
    assert_eq!(read("SELECT name FROM event_names"), "test");
    // The Event that the second Issue started with is gone.
    let history = "SELECT concat_ws('-', issue_id, kind, happened_at, event, releases.name)
        FROM issue_history LEFT JOIN releases ON releases.id = release ORDER BY issue_history.id";
    assert_eq!(read(history), "5-new-30-7 4-new-10-8-blue");
}

#[test]
fn the_tags_of_events_from_before_they_were_counted_are_counted() {
    let mut main = Connection::open_in_memory().unwrap();
    let before = migrations::MAIN
        .iter()
        .position(|it| it.name == "0012_tag_breakdowns");
    migrations::run(&mut main, &migrations::MAIN[..before.unwrap()], &clock()).unwrap();
    // The first 10 of 50 have the same customer, and the others one each. The notes differ after 200 characters.
    let fill = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
        INSERT INTO projects (id, organisation_id, name, created_at) VALUES (1, 1, 'Shop', 0);
        INSERT INTO issues (id, organisation_id, project_id, title, event_count, first_seen_at, last_seen_at)
        VALUES (4, 1, 1, 'Not paid', 50, 0, 0), (5, 1, 1, 'Closed', 1, 0, 0);
        WITH RECURSIVE numbers (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < 51)
        INSERT INTO events (id, organisation_id, project_id, issue_id, number, event_id, happened_at,
            received_at, payload)
        SELECT n, 1, 1, if(n = 51, 5, 4), n, CAST(n AS BLOB), 0, 0, '' FROM numbers;
        INSERT INTO event_tags SELECT id, 'region', 'eu', 1 FROM events;
        INSERT INTO event_tags SELECT id, 'customer', max(id, 10), 1 FROM events WHERE id <= 50;
        INSERT INTO event_tags
        SELECT id, 'note', replace(hex(zeroblob(100)), '0', 'é') || id, 1 FROM events WHERE id <= 2;";
    main.execute_batch(fill).unwrap();
    migrations::run(&mut main, migrations::MAIN, &clock()).unwrap();

    let read = |sql: &str| {
        let mut query = main.prepare(sql).unwrap();
        let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap().join(" ")
    };
    let keys = "SELECT concat_ws('-', issue_id, key, count(*), sum(events), sum(missed))
        FROM issue_tags GROUP BY issue_id, key";
    // 30 values have a row. The other 11 are in none of them, but add up with them to all 50.
    assert_eq!(
        read(keys),
        "4-customer-30-50-11 4-note-1-2-0 4-region-1-50-0 5-region-1-1-0"
    );
    let most = "SELECT concat(events - missed) FROM issue_tags WHERE value = '10'";
    assert_eq!(read(most), "10");
    let note = "SELECT value FROM issue_tags WHERE key = 'note'";
    assert_eq!(read(note), format!("{}…", "é".repeat(200)));
}

#[test]
fn events_from_before_the_dashboard_counted_them_are_counted() {
    let mut main = Connection::open_in_memory().unwrap();
    let before = migrations::MAIN
        .iter()
        .position(|it| it.name == "0017_dashboard");
    migrations::run(&mut main, &migrations::MAIN[..before.unwrap()], &clock()).unwrap();
    // An hour has 3,600,000 milliseconds. The Event of the last Regression is deleted.
    let fill = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
        INSERT INTO projects (id, organisation_id, name, created_at)
        VALUES (1, 1, 'Shop', 0), (2, 1, 'Till', 0);
        INSERT INTO issues (id, organisation_id, project_id, title, event_count, first_seen_at, last_seen_at)
        VALUES (4, 1, 1, 'Not paid', 3, 3600000, 7200000), (5, 1, 2, 'Closed', 2, -1, 10);
        INSERT INTO events (id, organisation_id, project_id, issue_id, number, event_id, happened_at,
            received_at, payload)
        VALUES (1, 1, 1, 4, 1, x'01', 3600000, 3600000, ''), (2, 1, 1, 4, 2, x'02', 7199999, 7200000, ''),
            (3, 1, 1, 4, 3, x'03', 7200000, 7200005, ''), (4, 1, 2, 5, 1, x'04', -1, 0, '');
        INSERT INTO issue_history (organisation_id, issue_id, kind, happened_at, event)
        VALUES (1, 4, 'new', 3600000, 1), (1, 4, 'resolved', 7200001, NULL),
            (1, 4, 'regression', 7200009, 3), (1, 5, 'regression', 20, 99);";
    main.execute_batch(fill).unwrap();
    migrations::run(&mut main, migrations::MAIN, &clock()).unwrap();

    let read = |sql: &str| {
        let mut query = main.prepare(sql).unwrap();
        let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap().join(" ")
    };
    let hours = "SELECT concat_ws(':', project_id, hour_at, events, new_issues) FROM event_hours";
    assert_eq!(read(hours), "1:3600000:2:1 1:7200000:1:0 2:-3600000:1:1");
    let regressions = "SELECT concat_ws(':', project_id, arrived_at, issue_id) FROM regressions";
    assert_eq!(read(regressions), "1:7200005:4 2:20:5");
}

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

#[test]
fn the_purge_empties_every_table_of_the_backlog_with_what_a_project_sent() {
    let mut backlog = Connection::open_in_memory().unwrap();
    migrations::run(&mut backlog, migrations::BACKLOG, &clock()).unwrap();
    let sql = "SELECT tables.name FROM pragma_table_list AS tables JOIN pragma_table_info(tables.name) AS columns
        WHERE tables.schema = 'main' AND columns.name = 'project_id' ORDER BY tables.name";
    let mut query = backlog.prepare(sql).unwrap();
    let tables = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
    for table in tables {
        let table = table.unwrap();
        assert!(
            backlog::OF_A_PROJECT.contains(&table.as_str()),
            "the Purge leaves {table}: delete it in `backlog::purge`, and name it in `OF_A_PROJECT`"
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
