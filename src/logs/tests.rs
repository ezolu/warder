//! What no page shows: that a search has the indexes it needs, and how it can be stored.

use std::{fs, path::Path};

use rusqlite::{Connection, Params, Transaction};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Dictionaries, IDS_A_MICROSECOND, NewLogs, Search, storing::LONGEST_INDEXED};
use crate::{
    ManualClock,
    storage::{Envelope, Error, LogFile, Queue, Storage},
};

const NOW: &str = "2030-01-01T12:00:00Z";

struct Shop {
    data_dir: TempDir,
    storage: Storage,
    dictionaries: Dictionaries,
    file: LogFile,
}

impl Shop {
    async fn open() -> Self {
        let data_dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(NOW.parse().unwrap()).clock();
        let storage = Storage::open(data_dir.path(), &clock).unwrap();
        let add_project = |main: &Transaction<'_>| {
            let sql = "INSERT INTO organisations (id, name, created_at) VALUES (1, 'Acme', 0);
                INSERT INTO projects (id, organisation_id, name, created_at) VALUES (1, 1, 'Shop', 0)";
            Ok::<_, Error>(main.execute_batch(sql)?)
        };
        storage.write(add_project).await.unwrap();
        Self {
            data_dir,
            dictionaries: Dictionaries::new(&storage),
            storage,
            file: LogFile {
                project_id: 1,
                day: "2030-01-01".parse().unwrap(),
            },
        }
    }

    async fn store(&mut self, logs: &[Value]) {
        let batch = json!({ "items": logs }).to_string();
        let mut new = NewLogs::default();
        let envelope = Envelope {
            queue: Queue::EventsAndLogs,
            organisation_id: 1,
            project_id: self.file.project_id,
            received_at: NOW.parse().unwrap(),
            event_id: None,
            items: Vec::new(),
            log_bytes: 0,
        };
        let added = new.add(&mut self.dictionaries, 1, &envelope, batch.as_bytes());
        added.unwrap().unwrap();
        new.store(&self.storage, &super::Live::default())
            .await
            .unwrap();
    }

    fn read<T>(&self, work: impl FnOnce(&Transaction<'_>) -> Result<T, Error>) -> T {
        let files = self.storage.log_files();
        files
            .read(self.file, |file, _| work(file))
            .unwrap()
            .unwrap()
    }

    /// The seconds of the Logs that `condition` finds, which must come from an index and in the order of
    /// time, the latest first.
    fn find(&self, table: &str, id: &str, condition: &str, values: impl Params + Copy) -> Vec<i64> {
        let sql = format!("SELECT {id} FROM {table} WHERE {condition} ORDER BY {id} DESC");
        self.read(|file| {
            let plan = plan(file, &sql, values);
            assert!(!plan.contains("TEMP B-TREE"), "{sql}: {plan}");
            let is_index = plan.contains("INDEX") || plan.contains("PRIMARY KEY");
            assert!(is_index, "{sql}: {plan}");
            let mut query = file.prepare(&sql)?;
            let ids = query.query_map(values, |row| row.get::<_, i64>(0))?;
            let seconds = ids.map(|id| Ok(id? / IDS_A_MICROSECOND / 1_000_000));
            seconds.collect()
        })
    }
}

fn plan(file: &Connection, sql: &str, values: impl Params) -> String {
    let mut query = file.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let steps = query.query_map(values, |row| row.get::<_, String>(3));
    let steps: Result<Vec<_>, _> = steps.unwrap().collect();
    steps.unwrap().join("; ")
}

fn log(second: u32, message: &str, attributes: &Value) -> Value {
    json!({
        "timestamp": format!("2030-01-01T00:00:{second:02}Z"),
        "body": message,
        "trace_id": format!("{:032x}", second % 2),
        "attributes": attributes,
    })
}

#[tokio::test]
async fn words_attributes_traces_and_templates_have_an_index_in_the_order_of_time() {
    let mut shop = Shop::open().await;
    let long = "é".repeat(LONGEST_INDEXED);
    let start = "é".repeat(LONGEST_INDEXED / 2);
    let template = json!({ "value": "Paid {order}" });
    shop.store(&[
        log(
            3,
            "The payment timed out",
            &json!({
                "order": { "value": 17, "type": "integer" },
                "paid": { "value": false, "type": "boolean" },
                "note": { "value": long, "type": "string" },
                "server.address": { "value": "web-1", "type": "string" },
            }),
        ),
        log(
            1,
            "Paid 17",
            &json!({
                "order": { "value": 17, "type": "integer" },
                "paid": { "value": true, "type": "boolean" },
                "seconds": { "value": 1, "type": "double" },
                "sentry.message.template": template,
                "sentry.environment": { "value": "production" },
            }),
        ),
    ])
    .await;
    shop.store(&[log(
        2,
        "Café paid, timed at noon, out",
        &json!({
            "order": { "value": "17", "type": "string" },
            "places": { "value": ["Leeds", "Lyon", "Leeds"], "type": "array" },
            "seconds": { "value": 2.5, "type": "double" },
            "sentry.message.template": template,
            "sentry.environment": { "value": "production" },
            "sentry.release": { "value": "shop@1" },
        }),
    )])
    .await;

    let words = |text: &str| shop.find("words", "rowid", "words MATCH ?1", [text]);
    assert_eq!(words("paid"), [2, 1]);
    assert_eq!(words("timed"), [3, 2]);
    assert_eq!(words("\"timed out\""), [3]);
    assert_eq!(words("cafe"), [2]);

    let of_key = "key = (SELECT id FROM attribute_keys WHERE key = ?1)";
    let values = "attribute_values";
    let equal = format!("{of_key} AND value = ?2");
    let has = |key: &str, value: rusqlite::types::Value| {
        shop.find(values, "log", &equal, rusqlite::params![key, value])
    };
    assert_eq!(has("order", 17.into()), [3, 1]);
    assert_eq!(has("order", "17".to_owned().into()), [2]);
    assert_eq!(has("paid", vec![1].into()), [1]);
    assert!(has("paid", 1.into()).is_empty());
    assert_eq!(has("places", "Leeds".to_owned().into()), [2]);
    assert_eq!(has("note", start.into()), [3]);
    assert!(has("server.address", "web-1".to_owned().into()).is_empty());
    let range: Vec<f64> = shop.read(|file| {
        let sql = format!("SELECT value FROM {values} WHERE {of_key} AND value > 1.5");
        assert!(plan(file, &sql, ["seconds"]).contains("value>?"));
        let mut query = file.prepare(&sql)?;
        let found = query.query_map(["seconds"], |row| row.get(0))?;
        Ok(found.collect::<Result<_, _>>()?)
    });
    assert_eq!(range, [2.5]);

    let trace = u128::from(true).to_be_bytes();
    assert_eq!(shop.find("logs", "id", "trace_id = ?1", [trace]), [3, 1]);
    let of_template = "template = (SELECT id FROM templates WHERE template = ?1)";
    let template = ["Paid {order}"];
    assert_eq!(shop.find("logs", "id", of_template, template), [2, 1]);

    let once: (i64, i64) = shop.read(|file| {
        let sql = "SELECT (SELECT count(*) FROM names), (SELECT count(*) FROM templates)";
        Ok(file.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?)
    });
    assert_eq!(once, (2, 1));
}

#[tokio::test]
async fn logs_that_find_no_id_in_their_microsecond_get_one_in_the_next() {
    let mut shop = Shop::open().await;
    shop.store(&[log(1, "First", &json!({}))]).await;
    let first = 1_000_000 * IDS_A_MICROSECOND;
    let fill = move |file: &Transaction<'_>| {
        let sql = "UPDATE logs SET id = ?2 WHERE id = ?1";
        Ok(file
            .execute(sql, [first, first + IDS_A_MICROSECOND - 1])
            .map(drop)?)
    };
    let filled = shop.storage.write_logs(shop.file, [].into(), fill);
    filled.await.unwrap();
    let more = ["Second", "Third"].map(|message| log(1, message, &json!({})));
    shop.store(&more).await;
    let ids: Vec<i64> = shop.read(|file| {
        let mut query = file.prepare("SELECT id - ?1 FROM logs ORDER BY id")?;
        let ids = query.query_map([first + IDS_A_MICROSECOND], |row| row.get(0))?;
        Ok(ids.collect::<Result<_, _>>()?)
    });
    assert_eq!(ids, [-1, 0, 1]);
}

/// What was stored has to find the same Logs in later versions. If this has to change, so does the version.
#[test]
fn a_search_is_stored_with_a_version_and_the_types_of_its_values() {
    let text = "(\"timed out\" OR severity>=warn) environment:production -release:42 pattern:\"Paid {0}\" \
        trace_id:0AF7651916CD43DD8448EB211C80319C span_id:b7ad6b7169203331 attr.release:\"42\" \
        a:18446744073709551615 b>=3.0 c>-3 d<1 e<=1 f:true g:[1,\"two\"]";
    let attribute = |key: &str, comparison: &str, value: Value| json!({ "attribute": { "key": key, "comparison": comparison, "value": value } });
    let stored = json!({
        "version": "1",
        "condition": { "all": [
            { "any": [{ "text": "timed out" }, { "severity": { "lowest": 13, "highest": 24 } }] },
            { "environment": "production" },
            { "not": { "release": "42" } },
            { "pattern": "Paid {0}" },
            { "trace": "0af7651916cd43dd8448eb211c80319c" },
            { "span": "b7ad6b7169203331" },
            attribute("release", "equal", json!("42")),
            attribute("a", "equal", json!(u64::MAX)),
            attribute("b", "at_least", json!(3.0)),
            attribute("c", "greater", json!(-3)),
            attribute("d", "less", json!(1)),
            attribute("e", "at_most", json!(1)),
            attribute("f", "equal", json!(true)),
            attribute("g", "equal", json!([1, "two"])),
        ] },
    });
    let search = Search::parse(text).unwrap();
    assert_eq!(serde_json::to_value(&search).unwrap(), stored);
    let read: Search = serde_json::from_str(&stored.to_string()).unwrap();
    assert_eq!(read, search);
    let all = json!({ "version": "1", "condition": null });
    assert_eq!(
        serde_json::to_value(Search::parse(" ").unwrap()).unwrap(),
        all
    );
    let later = json!({ "version": "2", "condition": null });
    assert!(serde_json::from_value::<Search>(later).is_err());
}

/// The samples of a new dictionary are bounded, and a day with long Logs fills them before it runs out of Logs.
#[tokio::test]
async fn a_day_of_long_logs_still_gives_the_next_a_dictionary_of_its_own() {
    let mut shop = Shop::open().await;
    let words = ["order", "paid", "refunded", "shipped", "cart", "timed out"];
    let logs: Vec<_> = (0..1000_usize)
        .map(|number| {
            let message: Vec<_> = (0..500)
                .map(|word| format!("{} {}", words[(number + word) % words.len()], number * word))
                .collect();
            json!({
                "timestamp": format!("2029-12-31T10:{:02}:{:02}Z", number / 60 % 60, number % 60),
                "body": message.join(" "),
                "attributes": {},
            })
        })
        .collect();
    for batch in logs.chunks(100) {
        shop.store(batch).await;
    }
    let next_day = json!({ "timestamp": "2030-01-01T00:00:01Z", "body": "Paid", "attributes": {} });
    shop.store(&[next_day]).await;
    let files = shop.storage.log_files();
    let dictionary = |day: &str| {
        let file = LogFile {
            project_id: 1,
            day: day.parse().unwrap(),
        };
        let kept = files.read(file, |_, kept| Ok(kept.to_vec()));
        kept.unwrap().unwrap()
    };
    assert_ne!(dictionary("2030-01-01"), dictionary("2029-12-31"));
}

/// Leaves at `path` what a power cut leaves of a new day of Logs while the writer turns it to WAL: a first page,
/// and the journal beside it that SQLite rolls back before anyone reads the file. Only a connection that can write
/// may roll it back.
fn cut_short(path: &Path) {
    let scratch = tempfile::tempdir().unwrap();
    let creating = scratch.path().join("creating.sqlite3");
    let writer = Connection::open(&creating).unwrap();
    // So small that what is written goes to the file before the commit, which never comes.
    writer.pragma_update(None, "cache_size", 1).unwrap();
    let sql = "BEGIN; CREATE TABLE started (x); INSERT INTO started VALUES (zeroblob(100000));";
    writer.execute_batch(sql).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::copy(&creating, path).unwrap();
    let mut journal = path.as_os_str().to_owned();
    journal.push("-journal");
    fs::copy(scratch.path().join("creating.sqlite3-journal"), journal).unwrap();
}

#[tokio::test]
async fn logs_are_stored_after_a_restart_in_a_day_whose_file_a_power_cut_left_half_created() {
    let mut shop = Shop::open().await;
    shop.storage.close().await;
    let path = shop.data_dir.path().join("logs/p1-d2030-01-01.sqlite3");
    cut_short(&path);

    let clock = ManualClock::new(NOW.parse().unwrap()).clock();
    shop.storage = Storage::open(shop.data_dir.path(), &clock).unwrap();
    shop.dictionaries = Dictionaries::new(&shop.storage);
    shop.store(&[log(1, "Paid after the power cut", &json!({}))])
        .await;
    let count = |file: &Transaction<'_>| {
        Ok(file.query_row("SELECT count(*) FROM logs", [], |row| row.get::<_, i64>(0))?)
    };
    assert_eq!(shop.read(count), 1);
}
