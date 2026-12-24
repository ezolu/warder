//! The built binary, killed again and again while SDKs send to it. Whatever it answered `200` must be there
//! once, at whatever moment it ended.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::task::{JoinSet, spawn_blocking};

use crate::support::{
    PATIENCE,
    browser::Browser,
    extension::TestExtension,
    internet::{Internet, Received},
    leftovers::{dangling, left_of},
    people::{PASSWORD, set_up_in},
    process::{WARDER, WarderProcess},
    sdk::{
        Sdk, check_in_envelope, create_project, envelope, event_id, logs_envelope,
        open_until_it_shows, open_until_it_shows_within,
    },
    server::TestServer,
    soon,
};
use warder::extension::Totals;

/// Those whose Events, Logs and Check-ins are fine. One more sends what cannot be processed.
const PROJECTS: usize = 3;
/// How many send to each Project at the same time.
const SENDERS: usize = 2;
/// How many envelopes cannot be processed.
const BAD: i64 = 4;

/// When to kill the server, from the moment that SDKs send to it.
#[derive(Clone, Copy, Debug)]
enum Moment {
    After(Duration),
    /// Right after something below this path has changed so many times. What is written one after the other
    /// is the Backlog, payloads, Logs, the main database, and the Backlog again.
    Change(&'static str, usize),
    /// Right after Check-ins were recorded so many times. They leave the Backlog a moment later.
    Recorded(usize),
}

/// Half of the rounds, from the first moment to the last, or all of them with `EVERY_MOMENT` set, as at night.
fn moments() -> Vec<Moment> {
    match env::var_os("EVERY_MOMENT") {
        Some(_) => moments_of(&[0, 1, 2, 3, 4, 5, 6, 7]),
        None => moments_of(&[0, 2, 5, 7]),
    }
}

/// Those of some rounds, each later than the one before.
fn moments_of(rounds: &[u64]) -> Vec<Moment> {
    let mut moments = Vec::new();
    for &round in rounds {
        moments.push(Moment::After(Duration::from_micros(500 + 7300 * round)));
        for path in [
            "backlog.sqlite3-wal",
            "events",
            "logs",
            "warder.sqlite3-wal",
        ] {
            moments.push(Moment::Change(path, 1 + round as usize * 3));
        }
        moments.push(Moment::Recorded(1 + round as usize));
    }
    moments
}

/// Returns when it has come.
fn wait_for(moment: Moment, data_dir: &Path) {
    match moment {
        Moment::After(time) => std::thread::sleep(time),
        Moment::Recorded(times) => {
            let main = Connection::open(data_dir.join("warder.sqlite3")).unwrap();
            let mut recorded = main
                .prepare("SELECT total(envelope) FROM recorded_check_ins")
                .unwrap();
            let mut recorded = || recorded.query_row([], |row| row.get::<_, f64>(0)).unwrap();
            wait_for_changes(times, &mut recorded);
        }
        Moment::Change(path, times) => {
            let path = data_dir.join(path);
            wait_for_changes(times, || state(&path));
        }
    }
}

/// Returns once what `look` gives has changed so many times.
fn wait_for_changes<T: PartialEq>(times: usize, mut look: impl FnMut() -> T) {
    let started = Instant::now();
    let mut last = look();
    let mut changes = 0;
    // It never sleeps, as what follows on a change comes soon.
    while changes < times {
        assert!(started.elapsed() < PATIENCE, "nothing changes");
        let now = look();
        if now != last {
            last = now;
            changes += 1;
        }
    }
}

/// Changes when something is written below `path`.
fn state(path: &Path) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
    // A file can be gone by the time it is looked at.
    let Ok(metadata) = fs::metadata(path) else {
        return Vec::new();
    };
    let mut state = vec![(path.to_owned(), metadata.len(), metadata.modified().ok())];
    if metadata.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            state.extend(self::state(&entry.path()));
        }
    }
    state
}

/// What one sender sent in one round.
#[derive(Default)]
struct Sent {
    /// The message of each Log.
    logs: Vec<String>,
    /// How many Events, which all belong to one Issue.
    events: usize,
    /// The number that the last of them has as a Tag. Each has another.
    last_event: usize,
    /// What got no answer. An SDK can send that again.
    unanswered: Option<String>,
}

/// Sends one envelope after the other until the server is gone.
async fn send_until_killed(sdk: Sdk, round: usize, sender: usize) -> Sent {
    let mut sent = Sent::default();
    for number in 0.. {
        let mut body = String::new();
        if number % 3 != 1 {
            let event = json!({
                "message": issue(round, sender),
                "fingerprint": [issue(round, sender)],
                "tags": { "number": number, "sender": sender },
                "extra": "a".repeat(if number % 5 == 0 { 50_000 } else { 100 }),
            });
            let id = event_id((round * 100 + sender) * 1_000_000 + number);
            body = envelope(&id, &event);
            sent.events += 1;
            sent.last_event = number;
        }
        if number % 3 != 0 {
            let messages = [0, 1].map(|log| format!("Paid {round}-{sender}-{number}-{log}"));
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            let now = now.unwrap().as_secs_f64();
            let attributes = json!({
                "sentry.environment": "production",
                "sentry.release": "1",
                "sentry.message.template": "Paid {order}",
            });
            let logs = messages.clone().map(|message| {
                json!({ "timestamp": now, "level": "info", "body": message, "attributes": attributes })
            });
            let logs = logs_envelope(&logs);
            if body.is_empty() {
                body = logs;
            } else {
                body += logs.split_once('\n').unwrap().1;
            }
            sent.logs.extend(messages);
        }
        match sdk.post().body(body.clone()).send().await {
            Ok(answer) => assert_eq!(answer.status(), 200),
            Err(_) => {
                sent.unanswered = Some(body);
                return sent;
            }
        }
        // Slow enough for processing to keep up, so that each step of it comes again and again.
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    sent
}

/// The Issue of each Project that is resolved in every round, and then comes back.
const RESOLVED: &str = "Comes back";

fn reopening(id: &str) -> Value {
    json!({ "message": RESOLVED, "fingerprint": [RESOLVED], "tags": { "id": id } })
}

/// Resolves that Issue in the Project with the id `project`, if it is there and open. What was in the Backlog when the
/// server was killed is processed meanwhile, such as the Event that reopened it. In every second round, all of it was
/// processed before, so that the server is killed while it processes the one that comes next.
async fn resolve(browser: &mut Browser, sdk: &Sdk, project: usize, round: usize) {
    let list = format!("/projects/{project}/issues?q=\"{RESOLVED}\"");
    let mut page = browser.open(&list).await;
    if round % 2 == 1 {
        let id = event_id((round * 100 + 98) * 1_000_000);
        sdk.capture(&id, &reopening(&id)).await;
        let found = format!("{list}+id:{id}");
        page = open_until_it_shows(browser, &found, "class=\"rows issues\"").await;
    }
    if let Some(listed) = page.issues().first() {
        let preview = browser.open(&listed.link).await;
        let resolved = browser.submit(&preview, "Resolve now", &[]).await;
        // One from the Backlog may have reopened it by now.
        assert_eq!(resolved.status, 200);
    }
}

/// Sends Events that reopen it until the server is gone, and returns the last, which got no answer.
async fn reopen_until_killed(sdk: Sdk, round: usize) -> String {
    for number in 0.. {
        let id = event_id((round * 100 + 99) * 1_000_000 + number);
        let body = envelope(&id, &reopening(&id));
        match sdk.post().body(body.clone()).send().await {
            Ok(answer) => assert_eq!(answer.status(), 200),
            Err(_) => return body,
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    unreachable!()
}

/// What happened to the Issue called `title`, the last first, each with the link to its Event if it has one.
async fn history(browser: &mut Browser, list: &str, title: &str) -> Vec<(String, Option<String>)> {
    let listed = browser.open(&format!("{list}&q=\"{title}\"")).await;
    let preview = browser.open(&listed.issues()[0].link).await;
    let mut page = browser.open(&preview.link("Open Issue").unwrap()).await;
    let mut entries = Vec::new();
    loop {
        let (_, history) = page.html.split_once(">History</h2>").unwrap();
        let history = history.split("</section>").next().unwrap();
        for row in history.split("<li>").skip(1) {
            let (_, what) = row.split_once("<b>").unwrap();
            let what = what.split('<').next().unwrap().to_owned();
            let event = row.split_once("<a href=\"").map(|(_, link)| link);
            let event = event.map(|link| link.split('"').next().unwrap().to_owned());
            entries.push((what, event));
        }
        let Some(older) = page.link("Older history") else {
            return entries;
        };
        page = browser.open(&older).await;
    }
}

/// The Issue of each Project that is muted until a volume, again whenever that has ended the Mute.
const MUTED: &str = "Is noise";

/// How many Events end each Mute. They come in more than one round.
const VOLUME: usize = 4;

/// What was sent of that Issue to one Project, always one after the other. An Event that got no answer is sent again
/// before the next one, so they are stored in the order of their numbers.
#[derive(Clone, Default)]
struct Noise {
    /// How many have an answer.
    sent: usize,
    /// The number of each Event that has to end a Mute.
    ends: Vec<usize>,
}

/// The number is in the last digits of the id, which no other Event has.
fn noise_id(number: usize) -> String {
    event_id(90_000_000_000 + number)
}

impl Noise {
    /// Returns whether it got an answer.
    async fn send(&mut self, sdk: &Sdk) -> bool {
        let event = json!({ "message": MUTED, "fingerprint": [MUTED] });
        let body = envelope(&noise_id(self.sent), &event);
        let Ok(answer) = sdk.post().body(body).send().await else {
            return false;
        };
        assert_eq!(answer.status(), 200);
        self.sent += 1;
        true
    }

    /// Sends the one that the last round ended with, and mutes the Issue in the Project with the id `project` if it is
    /// open. What is in the Backlog by then does not count.
    async fn mute(&mut self, browser: &mut Browser, sdk: &Sdk, project: usize) {
        assert!(self.send(sdk).await);
        let list = format!("/projects/{project}/issues?q=\"{MUTED}\"");
        if let Some(listed) = browser.open(&list).await.issues().first() {
            let preview = browser.open(&listed.link).await;
            let volume = VOLUME.to_string();
            let fields = [("events", &volume[..]), ("within", "2592000")];
            let muted = browser.submit(&preview, "Mute until that many", &fields);
            assert_eq!(muted.await.status, 200);
            self.ends.push(self.sent + VOLUME - 1);
        }
    }

    async fn send_until_killed(mut self, sdk: Sdk) -> Self {
        while self.send(&sdk).await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self
    }
}

/// The Issue of the job `pairs`, of which every third run fails.
const FAILING: &str = "pairs is failing in production";

/// The Check-ins of two jobs of one Project, sent one after the other.
#[derive(Clone, Default)]
struct Jobs {
    /// How many Check-ins of the job `pairs` have an answer. Two with the same id make a run, and one that got no answer
    /// is sent again before the next.
    paired: usize,
    /// Those of the job `alone` that have an answer, and those that have none. They have no id, so each is sent once and
    /// is a run. The number of each is how many seconds it says the run took.
    alone: BTreeSet<usize>,
    unanswered: BTreeSet<usize>,
}

impl Jobs {
    async fn send(sdk: &Sdk, slug: &str, status: &str, mut check_in: Value) -> bool {
        check_in["monitor_slug"] = slug.into();
        check_in["status"] = status.into();
        check_in["monitor_config"] =
            json!({ "schedule": { "type": "crontab", "value": "@yearly" } });
        let request = sdk.post().body(check_in_envelope(&check_in));
        let answer = request.send().await;
        assert!(answer.as_ref().is_ok_and(|it| it.status() == 200) || answer.is_err());
        answer.is_ok()
    }

    /// Returns whether it got an answer.
    async fn send_paired(&mut self, sdk: &Sdk) -> bool {
        let run = self.paired / 2;
        let status = match (self.paired % 2, run % 3) {
            (0, _) => "in_progress",
            (_, 0) => "error",
            _ => "ok",
        };
        let check_in = json!({ "check_in_id": event_id(run + 1) });
        let is_answered = Self::send(sdk, "pairs", status, check_in).await;
        self.paired += usize::from(is_answered);
        is_answered
    }

    async fn send_until_killed(mut self, sdk: Sdk) -> Self {
        loop {
            let number = self.alone.len() + self.unanswered.len() + 1;
            let check_in = json!({ "duration": number });
            let is_answered = Self::send(&sdk, "alone", "ok", check_in).await;
            let sent = match is_answered {
                true => &mut self.alone,
                false => &mut self.unanswered,
            };
            sent.insert(number);
            if !self.send_paired(&sdk).await {
                return self;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Checks that the Project at `address` has each run once.
    async fn check(mut self, browser: &mut Browser, sdk: &Sdk, address: &str) {
        // An even number, so that none is in progress.
        while !(self.send_paired(sdk).await && self.paired.is_multiple_of(2)) {}
        assert!(Self::send(sdk, "the-end", "ok", json!({})).await);
        // Those before it were processed by the time it shows.
        let list = format!("{address}/cron-monitors");
        let list = open_until_it_shows(browser, &list, "<b>the-end</b>").await;

        let pairs = all_runs(browser, &list.link("<b>pairs</b>").unwrap()).await;
        assert_eq!(pairs.len(), self.paired / 2);
        let failed = pairs.iter().filter(|(result, _)| result == "Failed");
        let failed = failed.count();
        assert_eq!(failed, pairs.len().div_ceil(3));
        // Its Issue has each of them once.
        let page = browser.open(&list.link("<b>pairs</b>").unwrap()).await;
        let issue = browser.open(&page.link("Open the Issue").unwrap()).await;
        issue.shows(&format!("<b>{failed} failures</b>"));
        assert!(pairs.iter().all(|(result, _)| result != "In progress"));

        let alone = all_runs(browser, &list.link("<b>alone</b>").unwrap()).await;
        let seconds = alone.iter().map(|(_, took)| {
            let mut parts = took.split(' ');
            let mut seconds = 0;
            while let (Some(number), Some(unit)) = (parts.next(), parts.next()) {
                let unit = match unit {
                    "s" => 1,
                    "min" => 60,
                    _ => panic!("{took}"),
                };
                seconds += number.parse::<usize>().unwrap() * unit;
            }
            seconds
        });
        let recorded: BTreeSet<_> = seconds.collect();
        assert_eq!(recorded.len(), alone.len(), "some were recorded twice");
        assert!(self.alone.len() > moments().len() / 2, "{:?}", self.alone);
        assert!(recorded.is_superset(&self.alone));
        self.alone.extend(self.unanswered);
        assert!(recorded.is_subset(&self.alone));
    }
}

/// The result of each run on the page at `address` and those that follow, and how long it took.
async fn all_runs(browser: &mut Browser, address: &str) -> Vec<(String, String)> {
    let mut page = browser.open(address).await;
    let mut runs = Vec::new();
    loop {
        for row in page.html.split("<tr><td>").skip(1) {
            let row = row.split("</td></tr>").next().unwrap();
            let (rest, took) = row.rsplit_once("<td>").unwrap();
            let (_, result) = rest.split_once("data-variant=\"").unwrap();
            let result = result.split_once('>').unwrap().1.split('<').next();
            runs.push((result.unwrap().to_owned(), took.to_owned()));
        }
        let Some(older) = page.link("Older runs") else {
            return runs;
        };
        page = browser.open(&older).await;
    }
}

fn issue(round: usize, sender: usize) -> String {
    format!("Round {round} of sender {sender}")
}

/// Starts the server again, for the same people and SDKs.
async fn start(data_dir: &Path, before: &Browser) -> (WarderProcess, Browser, Vec<Sdk>) {
    let warder = WARDER.start(data_dir);
    let mut browser = Browser::at(warder.url(""), warder.url(""));
    browser.cookies = before.cookies.clone();
    let mut sdks = Vec::new();
    for project in 1..=PROJECTS {
        let settings = format!("/projects/{project}/settings");
        sdks.push(Sdk::new(&browser.open(&settings).await));
    }
    (warder, browser, sdks)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn everything_that_was_answered_is_there_once_whenever_the_server_is_killed() {
    let data_dir = tempfile::tempdir().unwrap();
    let data_dir = data_dir.path();
    let warder = WARDER.start(data_dir);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    for _ in 0..PROJECTS {
        create_project(&mut browser, "Checkout").await;
    }
    let bad = Sdk::new(&create_project(&mut browser, "Bad").await);
    let main = Connection::open(data_dir.join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = 'Bad'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    drop(main);
    for number in 0..BAD {
        bad.capture(&event_id(number as usize), &json!({ "message": "Bad" }))
            .await;
    }
    warder.kill();

    let mut logs = vec![BTreeSet::new(); PROJECTS];
    let mut issues = vec![BTreeMap::new(); PROJECTS];
    let mut noise = vec![Noise::default(); PROJECTS];
    let mut jobs = vec![Jobs::default(); PROJECTS];
    let mut unanswered: Vec<(usize, String)> = Vec::new();
    for (round, moment) in moments().into_iter().enumerate() {
        let (warder, mut browser, sdks) = start(data_dir, &browser).await;
        let mut sending = JoinSet::new();
        let mut reopening = JoinSet::new();
        let mut making_noise = JoinSet::new();
        let mut checking_in = JoinSet::new();
        for (project, sdk) in sdks.iter().enumerate() {
            resolve(&mut browser, sdk, project + 1, round).await;
            let mut noise = std::mem::take(&mut noise[project]);
            noise.mute(&mut browser, sdk, project + 1).await;
            let sending = noise.send_until_killed(sdk.clone());
            making_noise.spawn(async move { (project, sending.await) });
            let sending = std::mem::take(&mut jobs[project]).send_until_killed(sdk.clone());
            checking_in.spawn(async move { (project, sending.await) });
            let sdk = sdk.clone();
            reopening.spawn(async move { (project, reopen_until_killed(sdk, round).await) });
        }
        for sender in 0..PROJECTS * SENDERS {
            let project = sender % PROJECTS;
            let sdk = sdks[project].clone();
            sending.spawn(
                async move { (project, sender, send_until_killed(sdk, round, sender).await) },
            );
        }
        // Beside the others, and perhaps in vain again.
        let mut sending_again = JoinSet::new();
        for (project, body) in unanswered {
            let request = sdks[project].post().body(body.clone());
            sending_again.spawn(async move {
                let answer = request.send().await;
                assert!(answer.as_ref().is_ok_and(|it| it.status() == 200) || answer.is_err());
                answer.is_err().then_some((project, body))
            });
        }
        let killed = {
            let data_dir = data_dir.to_owned();
            spawn_blocking(move || {
                wait_for(moment, &data_dir);
                warder.kill()
            })
        };
        let killed = killed.await.unwrap();
        for entry in &killed.log {
            // Nothing went wrong but what was meant to.
            let is_fine = entry["level"] == "INFO" || entry["fields"]["project"] == PROJECTS + 1;
            assert!(is_fine, "{moment:?}: {entry}");
        }
        unanswered = sending_again
            .join_all()
            .await
            .into_iter()
            .flatten()
            .collect();
        while let Some(sent) = sending.join_next().await {
            let (project, sender, sent) = sent.unwrap();
            logs[project].extend(sent.logs);
            if sent.events > 0 {
                issues[project].insert(issue(round, sender), (sent.events, sent.last_event));
            }
            unanswered.extend(sent.unanswered.map(|body| (project, body)));
        }
        unanswered.extend(reopening.join_all().await);
        for (project, sent) in making_noise.join_all().await {
            noise[project] = sent;
        }
        for (project, sent) in checking_in.join_all().await {
            jobs[project] = sent;
        }
    }

    let (warder, mut browser, sdks) = start(data_dir, &browser).await;
    for (project, body) in unanswered {
        assert_eq!(sdks[project].send(body).await.status, 200);
    }
    for (project, sdk) in sdks.iter().enumerate() {
        let address = format!("/projects/{}", project + 1);
        let jobs = std::mem::take(&mut jobs[project]);
        jobs.check(&mut browser, sdk, &address).await;
        let Noise { ends, .. } = &noise[project];
        let mut ends = ends.clone();
        assert!(ends.len() >= moments().len() / 8, "{ends:?}");
        // At least the last Mute is over then.
        for _ in 0..=VOLUME {
            assert!(noise[project].send(sdk).await);
        }
        // Those before it were processed by the time it shows.
        sdk.capture(&event_id(1), &json!({ "message": "The end" }))
            .await;
        let page = open_until_it_shows(&mut browser, &format!("{address}/issues"), "The end").await;
        let mut listed = page.issues();
        let mut page = page;
        while let Some(older) = page.link("Older Issues") {
            page = browser.open(&older).await;
            listed.extend(page.issues());
        }
        let count = listed.len();
        let mut found: BTreeMap<_, _> = listed
            .into_iter()
            .map(|issue| (issue.title.clone(), issue))
            .collect();
        assert_eq!(found.len(), count);
        assert_eq!(found.remove("The end").unwrap().events, "1 Event");
        // It is open if the last run failed.
        found.remove(FAILING);
        // The Dashboard counted each of them once as well, whatever has become of its Issue.
        let mut page = browser.open(&format!("{address}/issues?state=all")).await;
        let mut all = page.issues();
        while let Some(older) = page.link("Older Issues") {
            page = browser.open(&older).await;
            all.extend(page.issues());
        }
        // The failures of a job are no Events.
        let events = all.iter().filter(|issue| issue.title != FAILING);
        let events = events.map(|issue| {
            let (count, _) = issue.events.split_once(' ').unwrap();
            count.parse::<usize>().unwrap()
        });
        let expected = [all.len(), 2, events.sum()];
        let dashboard = browser.open("/").await;
        // The Projects have the same name, but each links to its own lists.
        let figures = ["new", "regressed", "events"].map(|what| {
            let start = format!("data-figure=\"{what}\" href=\"{address}/issues?");
            let (_, figure) = dashboard.html.split_once(&start).unwrap();
            let (_, count) = figure.split_once("<b>").unwrap();
            let count = count.split('<').next().unwrap().replace(',', "");
            count.parse::<usize>().unwrap()
        });
        assert_eq!(figures, expected);
        // It was reopened once each time that it had been resolved, and each time by another Event.
        let all = format!("{address}/issues?state=all");
        let history = history(&mut browser, &all, RESOLVED).await;
        let is_open = found.remove(RESOLVED).is_some();
        assert_eq!(is_open, history[0].0 != "Resolved");
        let mut happened = history.iter().rev().map(|(what, _)| what.as_str());
        assert_eq!(happened.next(), Some("New Issue"));
        for (number, what) in happened.enumerate() {
            let expected = ["Resolved", "Regression"][number % 2];
            assert_eq!(what, expected, "{history:?}");
        }
        assert!(history.len() >= moments().len(), "{history:?}");
        let caused = history.iter().filter_map(|(_, event)| event.as_ref());
        let events: BTreeSet<_> = caused.clone().collect();
        assert_eq!(events.len(), caused.count(), "{history:?}");
        // Each Mute was ended by the Event that was the last to be missing.
        let events = format!("{} Events", noise[project].sent);
        assert_eq!(found.remove(MUTED).unwrap().events, events);
        let mutes = self::history(&mut browser, &all, MUTED).await;
        let mut mutes = mutes.into_iter().rev();
        assert_eq!(mutes.next().unwrap().0, "New Issue");
        ends.reverse();
        while let Some(end) = ends.pop() {
            let (muted, _) = mutes.next().unwrap();
            let within = format!("Muted until {VOLUME} Events arrive within 30 days");
            assert_eq!(muted, within);
            let (ended, event) = mutes.next().unwrap();
            assert_eq!(ended, "Mute ended");
            let event = event.unwrap();
            assert!(event.ends_with(&noise_id(end)), "{event}: {end}");
        }
        assert_eq!(mutes.next(), None);
        let titles: Vec<_> = found.keys().collect();
        assert_eq!(titles, issues[project].keys().collect::<Vec<_>>());
        for (title, issue) in &found {
            let (events, last_event) = issues[project][title];
            let plural = if events == 1 { "" } else { "s" };
            assert_eq!(issue.events, format!("{events} Event{plural}"), "{title}");
            // All of them came within the hours of the sparkline.
            let in_all = format!(": {events} in all,");
            assert!(issue.described.contains(&in_all), "{title}: {issue:?}");
            let search = format!("{address}/issues?q=\"{title}\"+number:{last_event}");
            let searched = browser.open(&search).await.issues();
            let searched: Vec<_> = searched.iter().map(|issue| &issue.title).collect();
            assert_eq!(searched, [title], "{search}");
            let preview = browser.open(&issue.link).await;
            let issue = browser.open(&preview.link("Open Issue").unwrap()).await;
            assert!(!issue.html.contains("cannot be read"), "{title}");
            issue.shows(">Payload as JSON</a>");
            // Each was counted once for its Tags as well.
            let sender = title.rsplit(' ').next().unwrap();
            let counted = format!("{sender} {events} · 100%");
            assert_eq!(issue.counts("sender"), [counted], "{title}");
            let numbers = issue.counts("number").into_iter().map(|row| {
                let (row, _) = row.rsplit_once(" · ").unwrap();
                row.rsplit_once(' ').unwrap().1.parse::<usize>().unwrap()
            });
            assert_eq!(numbers.sum::<usize>(), events, "{title}");
        }

        let mut found = Vec::new();
        let mut page = browser.open(&format!("{address}/logs")).await;
        loop {
            found.extend(page.logs().into_iter().map(|log| log.message));
            // On a slow computer, a second may not be enough for all.
            let older = page.link("Older Logs");
            let Some(older) = older.or_else(|| page.link("Search older Logs")) else {
                break;
            };
            page = browser.open(&older).await;
        }
        found.sort();
        let expected: Vec<_> = logs[project].iter().cloned().collect();
        assert_eq!(found, expected);

        // This hour and those before it come from the counts that are kept.
        let page = browser.open(&format!("{address}/logs?range=24h")).await;
        for (group, value) in [
            ("Severity", "info"),
            ("Environment", "production"),
            ("Release", "1"),
            ("Log pattern", "Paid {order}"),
        ] {
            let counts = page.counts(group).join(" ").replace(',', "");
            assert_eq!(counts, format!("{value} {}", expected.len()), "{group}");
        }
    }
    // Each run has ended, and was judged once.
    let main = Connection::open(data_dir.join("warder.sqlite3")).unwrap();
    let sql = "SELECT count(*), total((SELECT count(*) FROM judgements WHERE run_id = runs.id) <> 1) FROM runs";
    let judged = main.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)));
    let (runs, not_once): (i64, f64) = judged.unwrap();
    assert!(runs > 0 && not_once == 0.0, "{not_once} of {runs}");
    // The bad ones were tried in each round, and are kept apart once each.
    let backlog = Connection::open(data_dir.join("backlog.sqlite3")).unwrap();
    let count = |sql| {
        backlog
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let all_set_aside = async {
        while count("SELECT count(*) FROM envelopes") > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(all_set_aside).await;
    assert_eq!(count("SELECT count(*) FROM set_aside"), BAD);
    assert_eq!(count("SELECT count(DISTINCT event_id) FROM set_aside"), BAD);
    assert_eq!(count("SELECT count(*) FROM tries"), 0);
    assert!(warder.stop().status.success());
}

/// One envelope with an Event and a Log, and how many bytes the Log has as ADR 0017 counts them.
struct Counted {
    message: String,
    bytes: i64,
    is_answered: bool,
}

/// Sends envelopes with an Event and a Log until the server is gone. None is sent again.
async fn send_counted_until_killed(sdk: Sdk, round: usize, sender: usize) -> Vec<Counted> {
    let mut sent = Vec::new();
    for number in 0.. {
        let message = format!("Counted {round}-{sender}-{number}");
        let id = event_id((round * 100 + sender) * 1_000_000 + number);
        let event = json!({ "message": "Counted", "extra": "a".repeat(100 + number % 7 * 9000) });
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let attributes = json!({
            "sentry.environment": "production",
            "number": { "value": number, "type": "integer" },
            "late": { "value": number % 2 == 0, "type": "boolean" },
        });
        let log = json!({
            "timestamp": now.unwrap().as_secs_f64(),
            "level": "info",
            "body": message,
            "attributes": attributes,
        });
        // The message, and each name with its value, where a number is 8 bytes and true or false 1.
        let bytes = message.len() + "sentry.environment".len() + "production".len() + 6 + 8 + 4 + 1;
        let logs = logs_envelope(&[log]);
        let body = envelope(&id, &event) + logs.split_once('\n').unwrap().1;
        let is_answered = match sdk.post().body(body).send().await {
            Ok(answer) => {
                assert_eq!(answer.status(), 200);
                true
            }
            Err(_) => false,
        };
        sent.push(Counted {
            message,
            bytes: bytes as i64,
            is_answered,
        });
        if !is_answered {
            return sent;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    sent
}

/// The messages of all Logs of the Project at `address`, which were all sent within the last hour.
async fn all_logs(browser: &mut Browser, address: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut page = browser.open(&format!("{address}/logs")).await;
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
async fn what_was_answered_is_counted_once_for_an_extension_whenever_the_server_is_killed() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().to_owned();
    let warder = WARDER.start(&data_dir);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    for _ in 0..PROJECTS {
        create_project(&mut browser, "Checkout").await;
    }
    // Those are set aside once they have failed three times, also over restarts.
    let bad = Sdk::new(&create_project(&mut browser, "Bad").await);
    let main = Connection::open(data_dir.join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = 'Bad'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    drop(main);
    for number in 0..BAD {
        bad.capture(&event_id(number as usize), &json!({ "message": "Bad" }))
            .await;
    }
    warder.kill();

    // Fewer than for the rest, as what is counted changes in the same transactions. No Check-ins are sent.
    let moments = moments_of(&[0, 1, 2]).into_iter();
    let moments = moments.filter(|moment| !matches!(moment, Moment::Recorded(_)));
    let mut sent: Vec<Vec<Counted>> = (0..PROJECTS).map(|_| Vec::new()).collect();
    for (round, moment) in moments.enumerate() {
        let (warder, _, sdks) = start(&data_dir, &browser).await;
        let mut sending = JoinSet::new();
        for sender in 0..PROJECTS * SENDERS {
            let project = sender % PROJECTS;
            let sdk = sdks[project].clone();
            sending.spawn(
                async move { (project, send_counted_until_killed(sdk, round, sender).await) },
            );
        }
        let killed = {
            let data_dir = data_dir.clone();
            spawn_blocking(move || {
                wait_for(moment, &data_dir);
                warder.kill()
            })
        };
        let killed = killed.await.unwrap();
        for entry in &killed.log {
            let is_fine = entry["level"] == "INFO" || entry["fields"]["project"] == PROJECTS + 1;
            assert!(is_fine, "{moment:?}: {entry}");
        }
        for (project, counted) in sending.join_all().await {
            sent[project].extend(counted);
        }
    }

    // What got no answer may have been taken. It was, if its Log is there.
    let (warder, mut browser, sdks) = start(&data_dir, &browser).await;
    let mut expected = Vec::new();
    for (project, sdk) in sdks.iter().enumerate() {
        let address = format!("/projects/{}", project + 1);
        sdk.capture(&event_id(1), &json!({ "message": "The end" }))
            .await;
        open_until_it_shows(&mut browser, &format!("{address}/issues"), "The end").await;
        let found = all_logs(&mut browser, &address).await;
        let mut taken = (1, 0);
        for counted in &sent[project] {
            let is_there = found.contains(&counted.message);
            assert!(is_there || !counted.is_answered, "{}", counted.message);
            if is_there {
                taken.0 += 1;
                taken.1 += counted.bytes;
            }
        }
        expected.push(taken);
    }
    let backlog = Connection::open(data_dir.join("backlog.sqlite3")).unwrap();
    let count = |sql| {
        backlog
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    soon(async {
        while count("SELECT count(*) FROM envelopes") > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(count("SELECT count(*) FROM set_aside"), BAD);
    drop(backlog);
    assert!(warder.stop().status.success());

    // As a binary built on the core reads them.
    let server = TestServer::start_in_with_extension(directory, TestExtension::new()).await;
    let usage = server.usage();
    let (events, log_bytes) = expected.iter().fold((BAD, 0), |(events, bytes), it| {
        (events + it.0, bytes + it.1)
    });
    assert_eq!(usage.totals(1), Totals { events, log_bytes });
    let now = jiff::Timestamp::now();
    let hour = jiff::SignedDuration::from_hours(1);
    for (project, (events, log_bytes)) in expected.into_iter().enumerate() {
        let hours = usage.hours(project as i64 + 1, now - 2 * hour, now + hour);
        let hours = hours.await.unwrap().into_iter().map(|hour| hour.taken);
        let sum = hours.fold((0, 0), |(events, bytes), it| {
            (events + it.events, bytes + it.log_bytes)
        });
        assert_eq!(sum, (events, log_bytes), "{project}");
    }
    server.stop().await;
}

/// How many rounds the server is killed in while it sends Notifications, and how many new Issues each round has.
const NOTIFYING_ROUNDS: usize = 9;
const NEW_ISSUES: usize = 3;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notification_is_never_lost_and_comes_again_unchanged_whenever_the_server_is_killed() {
    let internet = Internet::new();
    let mut receiver = internet
        .receiver_at("127.0.0.1:443", Some("localhost"))
        .await;
    let directory = tempfile::tempdir().unwrap();
    let trusted = directory.path().join("trusted.pem");
    fs::write(&trusted, internet.trusted()).unwrap();
    let data_dir = directory.path().join("data");
    let port = receiver.address.port();
    let hosts = format!("localhost:{port}=127.0.0.1,::1");
    let settings = [
        ("SSL_CERT_FILE", trusted.to_str().unwrap()),
        ("CHANNEL_HOSTS", hosts.as_str()),
    ];
    let start = async |cookies: Option<&Browser>| {
        let warder = WARDER.start_with(&data_dir, &settings);
        let mut browser = Browser::at(warder.url(""), warder.url(""));
        if let Some(before) = cookies {
            browser.cookies = before.cookies.clone();
        }
        (warder, browser)
    };
    let (warder, browser) = start(None).await;
    let (mut browser, _) = set_up_in(browser, "").await;
    create_project(&mut browser, "Shop").await;
    let page = browser.open("/projects/1/notifications").await;
    let hook = format!("https://localhost:{port}/in");
    let fields = [("name", "On call"), ("address", hook.as_str())];
    let added = browser.submit(&page, "Add webhook Channel", &fields).await;
    let fields = [("name", "Everything")];
    let ruled = browser.submit(&added, "Save new Alert rule", &fields).await;
    ruled.shows("The Alert rule was saved.");
    warder.kill();

    let main = || Connection::open(data_dir.join("warder.sqlite3")).unwrap();
    // As if the time had come, also for the next in the Channel's turn. The server uses the clock of the system, so a
    // minute would really pass otherwise. What waited a day would be dropped.
    let make_due = || {
        let now = jiff::Timestamp::now().as_millisecond();
        let sql = "UPDATE notifications SET due_at = ?1";
        main().execute(sql, [now]).unwrap();
        let sql = "UPDATE channels SET spaced_until = NULL";
        main().execute(sql, []).unwrap();
    };
    let is_empty = || {
        let sql = "SELECT count(*) FROM notifications";
        main()
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
            == 0
    };
    let mut delivered = Delivered::default();
    let mut held = Vec::new();
    let mut titles = BTreeSet::new();
    for round in 0..NOTIFYING_ROUNDS {
        // What the last round left goes out first, so that only this round's Notification is due below.
        receiver.reply("HTTP/1.1 204 No Content\r\n\r\n");
        make_due();
        let (warder, mut browser_now) = start(Some(&browser)).await;
        soon(async {
            while !is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        // A request arrives before the Notification is deleted.
        while !receiver.is_empty() {
            delivered.take(&receiver.next().await);
        }
        let sdk = Sdk::new(&browser_now.open("/projects/1/settings").await);
        for issue in 0..NEW_ISSUES {
            let title = format!("Round {round}, Issue {issue}");
            let event = json!({ "message": title, "fingerprint": [title] });
            sdk.capture(&event_id(round * 100 + issue + 1), &event)
                .await;
            titles.insert(title);
        }
        // Once they are in a Notification, they were gathered.
        let gathered = format!("Round {round}, Issue %");
        let count = || {
            let sql = "SELECT count(*) FROM notified_issues JOIN issues ON issues.id = issue_id WHERE title LIKE ?1";
            main()
                .query_row(sql, [&gathered], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let all_gathered = async {
            while count() < NEW_ISSUES as i64 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        soon(all_gathered).await;
        warder.kill();
        make_due();

        // Killed while the receiver holds this round's Notification, right after it got it, or once that was written
        // down.
        let hangs = round % 3 == 0;
        receiver.reply(if hangs {
            ""
        } else {
            "HTTP/1.1 204 No Content\r\n\r\n"
        });
        let (warder, _) = start(Some(&browser)).await;
        let ours = receiver.next().await;
        let id = delivered.take(&ours);
        assert!(
            delivered.notified[&id]
                .1
                .iter()
                .all(|it| it.starts_with(&format!("Round {round},")))
        );
        if hangs {
            held.push(id);
        }
        // The receiver answers at once, and the server may have written that down before a change to a file could be
        // seen, so the moment is when the Notification is gone.
        if round % 3 == 2 {
            soon(async {
                while !is_empty() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await;
        }
        warder.kill();
    }

    // Whatever waits goes out now.
    receiver.reply("HTTP/1.1 204 No Content\r\n\r\n");
    make_due();
    let (warder, mut browser) = start(Some(&browser)).await;
    while delivered.seen != titles {
        delivered.take(&receiver.next().await);
    }
    // Nothing is left to send.
    soon(async {
        while !is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    while !receiver.is_empty() {
        delivered.take(&receiver.next().await);
    }
    // Each Issue is in one Notification, however often that came.
    let named = delivered
        .notified
        .values()
        .flat_map(|(_, named)| named.iter());
    let named: Vec<_> = named.collect();
    let distinct: BTreeSet<_> = named.iter().collect();
    assert_eq!(distinct.len(), named.len(), "{:?}", delivered.notified);
    // Those that the receiver held when the server was killed came again.
    assert_eq!(held.len(), NOTIFYING_ROUNDS.div_ceil(3));
    for id in &held {
        assert!(delivered.times[id] >= 2, "{id}: {:?}", delivered.times);
    }
    browser.open("/").await;
    assert!(warder.stop().status.success());
}

/// The Notifications that arrived, by id, each with its body and the titles of its Issues.
#[derive(Default)]
struct Delivered {
    notified: BTreeMap<String, (Vec<u8>, BTreeSet<String>)>,
    /// The titles in all of them.
    seen: BTreeSet<String>,
    /// How many requests came with each id.
    times: BTreeMap<String, usize>,
}

impl Delivered {
    /// Returns the id.
    fn take(&mut self, one: &Received) -> String {
        let id = one.header("webhook-id").to_owned();
        *self.times.entry(id.clone()).or_default() += 1;
        let body = one.json();
        let named = body["issues"].as_array().unwrap().iter();
        let named: BTreeSet<String> = named
            .map(|issue| issue["title"].as_str().unwrap().to_owned())
            .collect();
        self.seen.extend(named.iter().cloned());
        match self.notified.get(&id) {
            // A repeat has the same id and body.
            Some((body, _)) => assert_eq!(body, &one.body, "{id}"),
            None => {
                self.notified.insert(id.clone(), (one.body.clone(), named));
            }
        }
        id
    }
}

/// What the Project to purge sends: so many Events, each of its own Issue and with Tags, and so many batches of Logs.
/// That is more than 20,000 rows, which take more than 40 transactions to delete.
const PURGED_EVENTS: usize = 800;
const PURGED_LOGS: usize = 20;

/// How long storing all that may take. It is no part of what is tested, and a slow computer needs much longer for it than
/// for anything that a test waits for.
const FILLING: Duration = Duration::from_secs(120);

/// When the binary is killed during a Purge.
#[derive(Clone, Copy)]
enum Kill {
    /// Once something below this path has changed, or the main database has after a restart.
    Changed(&'static str),
    /// Once a quarter of the rows that were left at its start are deleted, as [`rows_of_events`] counts them. So each such
    /// kill comes after several transactions that deleted rows, and there are always rows left for the next.
    Quarter,
}

/// How many rows the Events and Issues have, in the tables that have most of them, the first that the Purge deletes. It
/// is quick to count, so a kill follows soon after it is low enough.
fn rows_of_events(main: &Connection) -> i64 {
    let sql = "SELECT (SELECT count(*) FROM events) + (SELECT count(*) FROM event_tags)
        + (SELECT count(*) FROM issues) + (SELECT count(*) FROM issue_tags)";
    main.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn main_connection(data_dir: &Path) -> Connection {
    Connection::open(data_dir.join("warder.sqlite3")).unwrap()
}

/// Whether the server logged `message`.
fn has_logged(log: &[Value], message: &str) -> bool {
    log.iter().any(|line| line["fields"]["message"] == message)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_purge_that_is_killed_at_any_moment_carries_on_after_a_restart() {
    let data_dir = tempfile::tempdir().unwrap();
    let data_dir = data_dir.path();
    let warder = WARDER.start(data_dir);
    let browser = Browser::at(warder.url(""), warder.url(""));
    let (mut browser, _) = set_up_in(browser, "").await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    let main = Connection::open(data_dir.join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = 'Bad'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    let mut sending = JoinSet::new();
    for number in 0..PURGED_EVENTS {
        let sdk = checkout.clone();
        sending.spawn(async move {
            let title = format!("Issue {number}");
            let tags: serde_json::Map<_, _> = (0..12)
                .map(|tag| (format!("tag{tag}"), json!(format!("{number}-{tag}"))))
                .collect();
            let event = json!({ "message": title, "fingerprint": [title], "tags": tags });
            sdk.capture(&event_id(number), &event).await;
        });
        if sending.len() >= 16 {
            sending.join_next().await.unwrap().unwrap();
        }
    }
    sending.join_all().await;
    for batch in 0..PURGED_LOGS {
        let logs: Vec<_> = (0..20)
            .map(|log| json!({ "timestamp": jiff::Timestamp::now().as_second(), "level": "info", "body": format!("Paid {batch}-{log}") }))
            .collect();
        checkout.log(&logs).await;
    }
    for number in 0..2 {
        let bad = json!({ "message": "Bad" });
        checkout
            .capture(&event_id(PURGED_EVENTS + number), &bad)
            .await;
    }
    stock
        .capture(&event_id(1), &json!({ "message": "Out of stock" }))
        .await;
    let all = "/projects/1/issues?state=all";
    let last = format!("Issue {}", PURGED_EVENTS - 1);
    open_until_it_shows_within(&mut browser, all, &last, FILLING).await;
    open_until_it_shows(&mut browser, "/projects/2/issues", "Out of stock").await;
    let backlog = Connection::open(data_dir.join("backlog.sqlite3")).unwrap();
    let set_aside = || {
        let sql = "SELECT count(*) FROM set_aside";
        backlog
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let all_set_aside = async {
        while set_aside() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(FILLING, all_set_aside).await.unwrap();
    let left = left_of(data_dir, 1);
    assert_eq!(left["events"], PURGED_EVENTS as i64, "{left:?}");
    let filled = rows_of_events(&main_connection(data_dir));
    assert!(filled > 20_000, "{filled}");

    let settings = browser.open("/projects/1/settings").await;
    let typed = [("name", "Checkout"), ("password", PASSWORD)];
    let deleted = browser.submit(&settings, "Delete Project", &typed).await;
    assert_eq!(deleted.address, "/projects?show=pending");
    let main = data_dir.join("warder.sqlite3");
    let is_purged = move || {
        let main = Connection::open(&main).unwrap();
        let sql = "SELECT count(*) FROM purged_projects";
        main.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap() > 0
    };

    // Killed while it removes what waits in the Backlog, after its first files are gone, and after transactions that
    // delete its rows. On a busy computer, it may have got further by each kill.
    let watched = [
        Kill::Changed("backlog.sqlite3-wal"),
        Kill::Changed("events"),
        Kill::Changed("logs"),
        Kill::Quarter,
        Kill::Quarter,
        Kill::Quarter,
        Kill::Quarter,
        Kill::Quarter,
    ];
    let mut warder = Some(warder);
    let mut interrupted = 0;
    // How much of it was left after each kill.
    let mut left = Vec::new();
    for kill in watched {
        let path = data_dir.join(match kill {
            Kill::Changed(path) => path,
            Kill::Quarter => "warder.sqlite3-wal",
        });
        let rows = data_dir.join("warder.sqlite3-wal");
        // Its files may be gone already, and then the first transaction that deletes rows is the moment.
        let (running, before, rows) = match warder.take() {
            Some(running) => {
                let before = state(&path);
                let pending = browser.open("/projects?show=pending").await;
                let typed = [("name", "Checkout"), ("password", PASSWORD)];
                browser.submit(&pending, "Delete permanently", &typed).await;
                (running, before, None)
            }
            // It ended just before it was killed.
            None if is_purged() => break,
            None => {
                let mut running = WARDER.start(data_dir);
                // What it writes as it starts is no part of the Purge.
                running.until_logged("purging a Project");
                let rows = (state(&rows), rows);
                (running, state(&path), Some(rows))
            }
        };
        let is_purged_now = is_purged.clone();
        let main = main_connection(data_dir);
        let most = rows_of_events(&main) * 3 / 4;
        let watching = spawn_blocking(move || {
            let started = Instant::now();
            // What follows a change comes soon, so it never sleeps.
            for tried in 0_u64.. {
                let has_come = match kill {
                    Kill::Changed(_) => {
                        state(&path) != before
                            || rows
                                .as_ref()
                                .is_some_and(|(before, rows)| state(rows) != *before)
                    }
                    Kill::Quarter => rows_of_events(&main) <= most,
                };
                if has_come {
                    return;
                }
                if tried % 1000 == 0 && is_purged_now() {
                    return;
                }
                assert!(started.elapsed() < PATIENCE, "nothing changes");
            }
        });
        watching.await.unwrap();
        let exited = running.kill();
        if has_logged(&exited.log, "purging a Project") && !is_purged() {
            interrupted += 1;
        }
        left.push(rows_of_events(&main_connection(data_dir)));
    }
    // Every kill came in the middle of it, each of the last five after a quarter of what was left was deleted.
    assert_eq!(interrupted, watched.len(), "{left:?}");
    assert!(
        left[2..].windows(2).all(|pair| pair[1] <= pair[0] * 3 / 4),
        "{left:?}"
    );

    let warder = WARDER.start(data_dir);
    let mut after = Browser::at(warder.url(""), warder.url(""));
    after.cookies = browser.cookies.clone();
    let gone = async {
        while !left_of(data_dir, 1).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    soon(gone).await;
    assert_eq!(dangling(data_dir), Vec::<String>::new());
    after.open("/projects/2/issues").await.shows("Out of stock");
    let pending = after.open("/projects?show=pending").await;
    pending.shows("No Projects are pending deletion.");
    let mut dsn = checkout.dsn.clone();
    let port = warder
        .address()
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    dsn.set_port(Some(port)).unwrap();
    let event = envelope(&event_id(1), &json!({ "message": "It broke" }));
    assert_eq!(Sdk::with_dsn(dsn.as_str()).send(&event).await.status, 403);
    assert!(warder.stop().status.success());
}
