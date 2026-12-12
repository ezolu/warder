//! Whether Warder fits its budget (ADR 0016), which is the gate that every release passes. `docs/budget.md` says how to
//! run this and what came out.
//!
//! The release build runs in a container with 1 CPU and 512 MB. The load comes from this process, outside
//! those limits, and so does what watches it. To load Warder with something new, add it to `Load`, or to `Alongside`
//! for what people and Operators do meanwhile.

use std::{
    env,
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_compression::tokio::write::{BrotliEncoder, GzipEncoder};
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep, sleep_until},
};
use url::Url;

use crate::support::{
    browser::{Browser, Page},
    container::{BASE_URL, Binary, Container, Limits, Observer, Receiver, Sample},
    generated::{Application, Random, application_event, event_size, shop_log},
    people::set_up_in,
    sdk::{
        Answer, Sdk, answer, check_in_envelope, create_project, envelope, logs_envelope,
        open_until_it_shows,
    },
};

const EVENTS_A_SECOND: usize = 10;
const LOGS_A_SECOND: usize = 200;
/// The most memory of Warder's process under the budget's load, in bytes, with the files that are mapped into it.
const MEMORY: f64 = 100.0 * 1024.0 * 1024.0;
/// The most with a flood on top of that load, which fills ingest's room (ADR 0026).
const MEMORY_FLOODED: f64 = 128.0 * 1024.0 * 1024.0;
/// How often an idle server is looked at, in seconds, to see when anything was written.
const IDLE_STEP: u64 = 5;
/// How many times, which makes a minute.
const IDLE_STEPS: usize = 12;
/// For how many looks in a row the cgroup's writes to disk must stand still before the idle minute. The system writes
/// what was changed up to 35 seconds later, so this is 45 seconds.
const STILL_STEPS: usize = 9;
/// How many looks that may take, which is 5 minutes.
const SETTLING_STEPS: usize = 60;
/// The longest that anything may wait in the Backlog, in seconds. If that keeps growing, it gets here.
const LONGEST_WAIT: f64 = 5.0;

/// The Projects: the application, how it compresses, and how many of its processes run. One has many
/// times the load of another.
const PROJECTS: [(Application, Encoding, usize); 8] = [
    (app("storefront", "javascript"), Encoding::None, 4),
    (app("checkout", "python"), Encoding::Gzip, 12),
    (app("inventory", "python"), Encoding::Gzip, 8),
    (app("search", "node"), Encoding::GzipIfLarge, 6),
    (app("billing", "python"), Encoding::Brotli, 4),
    (app("mailer", "python"), Encoding::Gzip, 3),
    (app("partners", "node"), Encoding::GzipIfLarge, 2),
    (app("reports", "python"), Encoding::Brotli, 1),
];

const fn app(name: &'static str, platform: &'static str) -> Application {
    Application { name, platform }
}

/// How an SDK compresses what it sends.
#[derive(Clone, Copy)]
enum Encoding {
    None,
    Gzip,
    /// Node's does so above 32 KB.
    GzipIfLarge,
    Brotli,
}

/// One process of an application, with the connections of its SDK.
#[derive(Clone)]
struct Process {
    number: usize,
    app: Application,
    encoding: Encoding,
    sdk: Sdk,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Event,
    Logs,
}

/// One request, and how it went.
struct Sent {
    kind: Kind,
    items: usize,
    /// Of the envelope, before it was compressed.
    bytes: usize,
    body_bytes: usize,
    /// How long the answer took, in milliseconds.
    took: f64,
    /// How much later than planned it was sent, in milliseconds. If that is much, this computer is too slow.
    late: f64,
    /// `None` if it was taken whole.
    refused: Option<String>,
}

/// What is sent, and when. Nobody waits for an answer before sending the next, and nothing is sent twice.
struct Load {
    processes: Vec<Process>,
    start: Instant,
    seconds: usize,
    /// How much older the Logs are than they would be, in seconds. They have a file for each UTC day, so
    /// this decides how far that is.
    shift: f64,
    sent: Arc<Mutex<Vec<Sent>>>,
}

/// What was seen while a load ran.
struct Run {
    seconds: usize,
    sent: Vec<Sent>,
    /// Before it.
    fresh: Sample,
    /// One for each second.
    samples: Vec<Sample>,
    /// Once the Backlog was empty, or a minute after the end, and how many seconds after the end that was.
    left: Sample,
    drained: f64,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker, and takes a quarter of an hour"]
async fn the_release_build_fits_its_budget() {
    gate(Binary::Warder).await;
}

/// The same, with Warder built on the core with the Extension of the tests, which is asked about all that is sent,
/// keeps its tables, adds pages and runs a job, through which it sends a Notification (ADR 0017).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker, and takes a quarter of an hour"]
async fn built_with_an_extension_warder_fits_the_same_budget() {
    gate(Binary::WithExtension).await;
}

/// How many Logs are there from the 30 days before the run, so that a count of Log patterns has a month to read.
const LOGS_OF_A_MONTH: usize = 300_000;

/// The load of the budget, on a server with 30 days of Logs, Cron Monitors that are not due and Channels, while a count
/// of Log patterns over the 30 days follows the other, people open pages, and the Operator takes a backup. Then it is
/// left alone, and must neither write nor wake.
async fn gate(binary: Binary) {
    let limits = limits();
    let seconds = seconds(10.0);
    let hours = setting("HOURS", 0.0);
    let receiver = Receiver::start();
    // The receiver is at an address that is not public.
    let settings = [format!("CHANNEL_HOSTS={}:80=unencrypted", receiver.address)];
    // With limits from the start, unless much is stored first.
    let first_limits = (hours == 0.0).then_some(&limits);
    let warder = Container::start(binary, first_limits, &settings).await;
    let (mut browser, mut processes) = set_up(&warder).await;
    furnish(&mut browser, &processes, &receiver).await;
    let month_ago = now() - 29.0 * A_DAY;
    fill(&processes, month_ago, 28.0 * A_DAY, LOGS_OF_A_MONTH, 100).await;
    let (warder, shift) = if hours > 0.0 {
        let until = hours * 3600.0;
        let midnight = now() - until;
        let midnight = midnight - midnight % A_DAY;
        let logs = (until * LOGS_A_SECOND as f64) as usize;
        fill(&processes, midnight, until, logs, 500).await;
        until_drained(&mut warder.observe()).await;
        // With its limits, and nothing in memory that it did not read itself.
        let warder = warder.restart(Some(&limits)).await;
        for process in &mut processes {
            find(&warder, &mut process.sdk);
        }
        browser = browser.moved_to(warder.url.clone(), BASE_URL.to_owned());
        (warder, now() - midnight - until)
    } else {
        (warder, until_midnight_halfway(seconds))
    };
    let mut observer = warder.observe();
    until_drained(&mut observer).await;
    let before = observer.ask("stored").await;
    observer.ask("forget").await;
    let alongside = Alongside::start(&warder, binary, &browser, seconds);
    drop(browser);
    let run = run(&mut observer, processes, seconds, shift).await;
    let alongside = alongside.end(&receiver).await;

    // Until Warder's threads have ended. The system may still hold what Warder wrote before, which it writes up to 45
    // seconds later or more, and the page of SQLite's index of a database that a read last changed. It is told to
    // write all of that, and writes the last of it half a minute later still.
    sleep(Duration::from_secs(45)).await;
    observer.ask("sync").await;
    let settled = until_nothing_is_written(&mut observer).await;
    let mut idle = vec![observer.ask("process").await];
    for _ in 0..IDLE_STEPS {
        sleep(Duration::from_secs(IDLE_STEP)).await;
        idle.push(observer.ask("process").await);
    }
    let stored = observer.ask("stored").await;

    let mut report = Report::default();
    report.load(&run);
    report.backlog(&run);
    report.resources(&run, MEMORY);
    report.alongside(&alongside);
    report.idle(settled, &idle);
    report.stored(&run, &before, &stored, None);
    report.finish(&warder);
}

/// The same load, while one more Project sends as many Events of nearly 1 MB as it can, 50 at a time. That
/// is far over the budget, and many are refused. The others lose nothing (ADR 0014), and what was taken of the flood is
/// stored too. The process may take more memory than under the budget's load (ADR 0026).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker, and takes a few minutes"]
async fn a_flood_costs_the_others_nothing_and_takes_little_memory() {
    let warder = Container::start(Binary::Warder, Some(&limits()), &[]).await;
    let mut observer = warder.observe();
    let (mut browser, processes) = set_up(&warder).await;
    let noisy = sdk_of(&warder, &create_project(&mut browser, "noisy").await);
    drop(browser);
    let noisy_id: i64 = noisy.dsn.path().trim_matches('/').parse().unwrap();
    let app = app("noisy", "python");
    let mut random = Random::new(7);
    // The id in the envelope's own header is the one that counts.
    let mut large = || {
        envelope(
            "ID",
            &application_event(&mut random, &app, now(), 1_000_000),
        )
    };
    let large: Arc<Vec<_>> = Arc::new((0..20).map(|_| large()).collect());
    let mut flood = JoinSet::new();
    let taken = Arc::new(AtomicUsize::new(0));
    let refused = Arc::new(AtomicUsize::new(0));
    for sender in 0..50 {
        let (noisy, large) = (noisy.clone(), large.clone());
        let (taken, refused) = (taken.clone(), refused.clone());
        flood.spawn(async move {
            let mut random = Random::new(3_000 + sender as u64);
            // Together with the rest of the load.
            sleep(Duration::from_secs(2)).await;
            for number in 0.. {
                let id = random.hex(32);
                let event = large[(sender + number) % large.len()].replacen("ID", &id, 1);
                let status = noisy.send(event).await.status;
                let count = match status {
                    200 => &taken,
                    429 => &refused,
                    _ => panic!("answered {status}"),
                };
                count.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    let before = observer.ask("stored").await;
    let seconds = seconds(2.0);
    let shift = until_midnight_halfway(seconds);
    let run = run(&mut observer, processes, seconds, shift).await;
    while let Some(ended) = flood.try_join_next() {
        ended.unwrap();
    }
    flood.shutdown().await;
    until_drained(&mut observer).await;
    let stored = observer.ask("stored").await;

    let mut report = Report::default();
    let (taken, refused) = (
        taken.load(Ordering::Relaxed),
        refused.load(Ordering::Relaxed),
    );
    report.line(format!(
        "\nOf the flood, {taken} Events were taken and {refused} refused."
    ));
    report.load(&run);
    report.resources(&run, MEMORY_FLOODED);
    report.stored(&run, &before, &stored, Some(noisy_id));
    // Those that were under way as the flood was stopped may have been stored without their answer.
    let flooded = stored.get(&format!("events_of_{noisy_id}"));
    report.check(
        &format!("what was taken of the flood is stored ({flooded} Events, {taken} answered 200)"),
        flooded >= taken as f64 && flooded <= (taken + 50) as f64,
    );
    report.finish(&warder);
}

fn setting(name: &str, default: f64) -> f64 {
    env::var(name).map_or(default, |it| it.parse().unwrap())
}

/// How long the load runs.
fn seconds(minutes: f64) -> usize {
    let seconds = (setting("MINUTES", minutes) * 60.0) as usize;
    assert!(
        seconds >= 60 && seconds.is_multiple_of(5),
        "a run has at least a minute, and SDKs send every 5 seconds"
    );
    seconds
}

/// How much older the Logs must be for a new UTC day to start in the middle of the run. Warder takes none
/// from the future.
fn until_midnight_halfway(seconds: usize) -> f64 {
    (now() + seconds as f64 / 2.0) % A_DAY
}

fn limits() -> Limits {
    Limits {
        cpus: setting("CPUS", 1.0),
        megabytes: 512,
    }
}

/// Sends `logs` Logs of the `seconds` after `from` as fast as they are taken, in batches of `batch`, each of the time in
/// which a process writes so many. Their files grow with the day, and so does the work for each Log.
async fn fill(processes: &[Process], from: f64, seconds: f64, logs: usize, batch: usize) {
    let batches = logs / processes.len() / batch;
    let length = seconds / batches as f64;
    let mut sending = JoinSet::new();
    for process in processes.iter().cloned() {
        sending.spawn(async move {
            let mut random = Random::new(2_000 + process.number as u64 + from as u64);
            for number in 0..batches {
                let start = from + number as f64 * length;
                let mut times: Vec<_> = (0..batch).map(|_| random.seconds(length)).collect();
                times.sort_by(f64::total_cmp);
                let logs: Vec<_> = times
                    .iter()
                    .map(|after| shop_log(&mut random, start + after, 0.0))
                    .collect();
                let text = logs_of(&process.app, &logs);
                while process.sdk.send(&text).await.status != 200 {
                    sleep(Duration::from_secs(1)).await;
                }
            }
        });
    }
    while let Some(filled) = sending.join_next().await {
        filled.unwrap();
    }
}

/// Waits until nothing waits in the Backlog.
/// Returns once the cgroup's writes to disk have stood still for `STILL_STEPS` looks, with how many seconds before that
/// the last was counted, or `None` if they never do. Nothing here touches Warder's files.
async fn until_nothing_is_written(observer: &mut Observer) -> Option<u64> {
    let mut written = observer.ask("process").await.get("disk_bytes");
    let mut still = 0;
    for step in 1..=SETTLING_STEPS {
        sleep(Duration::from_secs(IDLE_STEP)).await;
        let now = observer.ask("process").await.get("disk_bytes");
        still = if now == written { still + 1 } else { 0 };
        written = now;
        if still == STILL_STEPS {
            return Some((step - STILL_STEPS) as u64 * IDLE_STEP);
        }
    }
    None
}

async fn until_drained(observer: &mut Observer) {
    while observer.ask("sample").await.get("waiting") > 0.0 {
        sleep(Duration::from_secs(1)).await;
    }
}

/// Sends the load, and takes a sample every second.
async fn run(observer: &mut Observer, processes: Vec<Process>, seconds: usize, shift: f64) -> Run {
    let fresh = observer.ask("sample").await;
    // The limits hold, here and on any other computer.
    assert_eq!(fresh.get("memory.max"), 512.0 * MB);
    assert_eq!(fresh.get("memory.swap.max"), 0.0);
    assert_eq!(fresh.get("processors"), 1.0);
    assert_eq!(fresh.get("cpu_max"), limits().cpus);
    let load = Load {
        processes,
        start: Instant::now() + Duration::from_secs(2),
        seconds,
        shift,
        sent: Arc::default(),
    };
    let sent = load.sent.clone();
    let start = load.start;
    let sending = tokio::spawn(load.send());
    let mut samples = Vec::new();
    for second in 0..=seconds {
        sleep_until(start + Duration::from_secs(second as u64)).await;
        samples.push(observer.ask("sample").await);
    }
    // The connections are closed with it.
    sending.await.unwrap();
    let ended = Instant::now();
    let (left, drained) = loop {
        let sample = observer.ask("sample").await;
        let took = ended.elapsed().as_secs_f64();
        if sample.get("waiting") == 0.0 || took > 60.0 {
            break (sample, took);
        }
        sleep(Duration::from_millis(100)).await;
    };
    let sent = std::mem::take(&mut *sent.lock().unwrap());
    Run {
        seconds,
        sent,
        fresh,
        samples,
        left,
        drained,
    }
}

/// Sets Warder up with the Projects, and returns the Owner's browser and the processes that send to them.
async fn set_up(warder: &Container) -> (Browser, Vec<Process>) {
    let browser = Browser::at(warder.url.clone(), BASE_URL.to_owned());
    let (mut browser, _) = set_up_in(browser, "").await;
    let mut processes = Vec::new();
    for (app, encoding, count) in PROJECTS {
        let settings = create_project(&mut browser, app.name).await;
        for _ in 0..count {
            processes.push(Process {
                number: processes.len(),
                app: app.clone(),
                encoding,
                sdk: sdk_of(warder, &settings),
            });
        }
    }
    (browser, processes)
}

/// The id of the Project that `sdk` sends to.
fn project_of(sdk: &Sdk) -> i64 {
    sdk.dsn.path().trim_matches('/').parse().unwrap()
}

/// Gives each Project a Cron Monitor that is not due for hours, and a webhook Channel to `receiver` with an Alert rule
/// for Regressions, to which a test is delivered. Nothing that the load sends makes either due, and nothing of them may
/// keep an idle server busy.
async fn furnish(browser: &mut Browser, processes: &[Process], receiver: &Receiver) {
    let later = (now() + 12.0 * 3600.0) % A_DAY;
    let (hour, minute) = ((later / 3600.0) as u32, (later % 3600.0 / 60.0) as u32);
    let mut projects: Vec<_> = processes.iter().map(|it| it.sdk.clone()).collect();
    projects.dedup_by_key(|it| project_of(it));
    for sdk in projects {
        let id = project_of(&sdk);
        let check_in = json!({
            "check_in_id": format!("{id:032x}"),
            "monitor_slug": "nightly",
            "status": "ok",
            "duration": 4.2,
            "environment": "production",
            "monitor_config": { "schedule": { "type": "crontab", "value": format!("{minute} {hour} * * *") } },
        });
        let answer = sdk.send(check_in_envelope(&check_in)).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        open_until_it_shows(browser, &format!("/projects/{id}/cron-monitors"), "nightly").await;

        let notifications = format!("/projects/{id}/notifications");
        let page = browser.open(&notifications).await;
        let address = format!("http://{}/hooks/{id}", receiver.address);
        let fields = [("name", "On call"), ("address", &address)];
        let added = browser.submit(&page, "Add webhook Channel", &fields).await;
        added.shows("The Channel was added.");
        // The Channels are numbered across all Projects, as these are.
        let channel = format!("channel-{id}");
        let fields = [
            ("name", "Regressions"),
            ("new_issues", ""),
            ("ended_mutes", ""),
            (&channel, "on"),
        ];
        let saved = browser.submit(&added, "Save new Alert rule", &fields).await;
        saved.shows("The Alert rule was saved.");
        let tested = browser.submit(&saved, "Send test", &[]).await;
        tested.shows("The test was delivered");
    }
}

/// The search that a count of Log patterns has to read every Log for, over the 30 days.
const A_MONTH_OF_PATTERNS: &str = "/logs?range=30d&view=patterns&q=NOT+lost";

/// What the Extension reminds Project 1's Channels of, through its job, a minute after it is told.
const REMINDER: &str = "Rotate the keys";

/// One page that was opened, and how.
struct Opened {
    address: String,
    status: u16,
    /// In milliseconds.
    took: f64,
    /// How far back a count of Log patterns got, if it did not count all.
    back_to: Option<String>,
}

/// What people and the Operator do while the load runs: one count of Log patterns over the 30 days after the other,
/// someone who opens the Dashboard, the lists and Self-health in turn, a backup, and, with the Extension, a reminder
/// that its job sends.
struct Alongside {
    stop: watch::Sender<bool>,
    counting: tokio::task::JoinHandle<Vec<Opened>>,
    reading: tokio::task::JoinHandle<Vec<Opened>>,
    operating: tokio::task::JoinHandle<Vec<(String, f64, String)>>,
}

/// What came of it.
struct DoneAlongside {
    counts: Vec<Opened>,
    pages: Vec<Opened>,
    /// Each command of the Operator, with how long it took in seconds and what it printed.
    commands: Vec<(String, f64, String)>,
    reminded: bool,
}

impl Alongside {
    fn start(warder: &Container, binary: Binary, browser: &Browser, seconds: usize) -> Self {
        let (stop, stopped) = watch::channel(false);
        let browser = || browser.moved_to(warder.url.clone(), BASE_URL.to_owned());
        let counting = tokio::spawn(open_again_and_again(
            browser(),
            vec![A_MONTH_OF_PATTERNS],
            Duration::ZERO,
            stopped.clone(),
        ));
        let mut pages = vec![
            "/",
            "/issues",
            "/logs",
            "/projects/1/cron-monitors",
            "/organisation/self-health",
        ];
        if matches!(binary, Binary::WithExtension) {
            pages.extend(["/plans", "/billing"]);
        }
        let reading = tokio::spawn(open_again_and_again(
            browser(),
            pages,
            Duration::from_millis(2_500),
            stopped,
        ));
        let mut commands = Vec::new();
        if matches!(binary, Binary::WithExtension) {
            let remind = ["remind", "1", "1", REMINDER, "Before the end of the month."];
            commands.push((10.0, remind.join(" "), warder.command(&remind)));
        }
        commands.push((
            seconds as f64 / 3.0,
            "backup".to_owned(),
            warder.command(&["backup"]),
        ));
        let operating = tokio::spawn(async move {
            let start = Instant::now();
            let mut done = Vec::new();
            for (after, command, running) in commands {
                sleep_until(start + Duration::from_secs_f64(after)).await;
                let started = Instant::now();
                let printed = running.await;
                done.push((command, started.elapsed().as_secs_f64(), printed));
            }
            done
        });
        Self {
            stop,
            counting,
            reading,
            operating,
        }
    }

    /// Ends what still goes on, and says what came of it once the Channels were sent what was due.
    async fn end(self, receiver: &Receiver) -> DoneAlongside {
        self.stop.send_replace(true);
        let commands = self.operating.await.unwrap();
        let reminds = commands
            .iter()
            .any(|(command, ..)| command.starts_with("remind"));
        // Its job sends it a minute after it was told, long before this.
        let reminded = receiver.received().contains(REMINDER);
        DoneAlongside {
            counts: self.counting.await.unwrap(),
            pages: self.reading.await.unwrap(),
            commands,
            reminded: reminded || !reminds,
        }
    }
}

/// Opens each of `addresses` in turn, waiting `between` after each, until `stopped`.
async fn open_again_and_again(
    mut browser: Browser,
    addresses: Vec<&'static str>,
    between: Duration,
    mut stopped: watch::Receiver<bool>,
) -> Vec<Opened> {
    let mut opened = Vec::new();
    for address in addresses.iter().cycle() {
        if *stopped.borrow() {
            break;
        }
        let started = Instant::now();
        let page = browser.open(address).await;
        let back_to = page.html.split("Counted back to ").nth(1);
        let back_to = back_to.and_then(|rest| rest.split(". Older").next());
        opened.push(Opened {
            address: (*address).to_owned(),
            status: page.status,
            took: started.elapsed().as_secs_f64() * 1000.0,
            back_to: back_to.map(str::to_owned),
        });
        let _ = tokio::time::timeout(between, stopped.wait_for(|it| *it)).await;
    }
    opened
}

/// An SDK with the DSN that the settings show, which finds the container.
fn sdk_of(warder: &Container, settings: &Page) -> Sdk {
    let mut sdk = Sdk::new(settings);
    find(warder, &mut sdk);
    sdk
}

/// Leads the SDK to where the container is now.
fn find(warder: &Container, sdk: &mut Sdk) {
    let reached_at: Url = warder.url.parse().unwrap();
    sdk.dsn.set_host(reached_at.host_str()).unwrap();
    sdk.dsn.set_port(reached_at.port()).unwrap();
}

fn now() -> f64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs_f64()
}

impl Load {
    /// Returns once everything is answered.
    async fn send(self) {
        let mut sending = JoinSet::new();
        for process in &self.processes {
            sending.spawn(self.logs(process.clone()));
        }
        sending.spawn(self.events());
        while let Some(sent) = sending.join_next().await {
            sent.unwrap();
        }
    }

    /// The Logs of one process. Most SDKs send what they have every 5 seconds. Every fourth process is
    /// one that ends with each request, and sends a few at a time.
    fn logs(&self, process: Process) -> impl Future<Output = ()> + use<> {
        let (start, seconds, sent) = (self.start, self.seconds, self.sent.clone());
        let shift = self.shift;
        let average = LOGS_A_SECOND / self.processes.len();
        async move {
            let mut random = Random::new(1_000 + process.number as u64);
            let every = if process.number % 4 == 3 { 1 } else { 5 };
            // Four write less than the average, and the next four as much more.
            let is_quiet = (process.number / 4).is_multiple_of(2);
            let count = every * if is_quiet { average - 2 } else { average + 2 };
            let first = random.seconds(every as f64);
            let mut sending = JoinSet::new();
            for round in 0..seconds / every {
                let due = start + Duration::from_secs_f64(first + (round * every) as f64);
                sleep_until(due - Duration::from_millis(200)).await;
                let mut times: Vec<_> = (0..count).map(|_| random.seconds(every as f64)).collect();
                times.sort_by(|one, other| other.total_cmp(one));
                let progress = (round * every) as f64 / seconds as f64;
                let now = now() - shift;
                let logs: Vec<_> = times
                    .iter()
                    .map(|ago| shop_log(&mut random, now - ago, progress))
                    .collect();
                let text = logs_of(&process.app, &logs);
                let request = send(process.clone(), due, Kind::Logs, count, text, sent.clone());
                sending.spawn(request);
            }
            while let Some(one) = sending.join_next().await {
                one.unwrap();
            }
        }
    }

    /// So many Events in each second, at random moments in it, from random processes.
    fn events(&self) -> impl Future<Output = ()> + use<> {
        let (start, seconds, sent) = (self.start, self.seconds, self.sent.clone());
        let processes = self.processes.clone();
        async move {
            let mut random = Random::new(1);
            let mut sending = JoinSet::new();
            for second in 0..seconds {
                let mut moments = [0.0; EVENTS_A_SECOND].map(|_: f64| random.seconds(1.0));
                moments.sort_by(f64::total_cmp);
                for (number, moment) in moments.into_iter().enumerate() {
                    let due = start + Duration::from_secs_f64(second as f64 + moment);
                    sleep_until(due - Duration::from_millis(200)).await;
                    let process = random.seconds(processes.len() as f64) as usize;
                    let process = processes[process].clone();
                    // One from each tenth of the sizes in every second, so that the average is always right.
                    let tenth = (number * 7 + second) % EVENTS_A_SECOND;
                    let part = (tenth as f64 + random.seconds(1.0)) / EVENTS_A_SECOND as f64;
                    let size = event_size(part);
                    let event = application_event(&mut random, &process.app, now(), size);
                    let id = random.hex(32);
                    let text = envelope(&id, &event);
                    sending.spawn(send(process, due, Kind::Event, 1, text, sent.clone()));
                }
                while let Some(one) = sending.try_join_next() {
                    one.unwrap();
                }
            }
            while let Some(one) = sending.join_next().await {
                one.unwrap();
            }
        }
    }
}

/// The envelope with `logs`, which are the shop's, as `app` would write them.
fn logs_of(app: &Application, logs: &[Value]) -> String {
    let logs: Vec<_> = logs
        .iter()
        .map(|log| serde_json::from_str(&log.to_string().replace("shop", app.name)).unwrap())
        .collect();
    logs_envelope(&logs)
}

async fn compress(encoding: Encoding, text: &str) -> (Option<&'static str>, Vec<u8>) {
    match encoding {
        Encoding::GzipIfLarge if text.len() <= 32 * 1024 => (None, text.into()),
        Encoding::None => (None, text.into()),
        Encoding::Gzip | Encoding::GzipIfLarge => {
            let mut encoder = GzipEncoder::new(Vec::new());
            encoder.write_all(text.as_bytes()).await.unwrap();
            encoder.shutdown().await.unwrap();
            (Some("gzip"), encoder.into_inner())
        }
        Encoding::Brotli => {
            // As Sentry's SDK for Python does.
            let quality = async_compression::Level::Precise(4);
            let mut encoder = BrotliEncoder::with_quality(Vec::new(), quality);
            encoder.write_all(text.as_bytes()).await.unwrap();
            encoder.shutdown().await.unwrap();
            (Some("br"), encoder.into_inner())
        }
    }
}

async fn send(
    process: Process,
    due: Instant,
    kind: Kind,
    items: usize,
    text: String,
    sent: Arc<Mutex<Vec<Sent>>>,
) {
    let (encoding, body) = compress(process.encoding, &text).await;
    let body_bytes = body.len();
    let mut request = process.sdk.post().body(body);
    if let Some(encoding) = encoding {
        request = request.header("content-encoding", encoding);
    }
    sleep_until(due).await;
    let started = Instant::now();
    let answer: Answer = answer(request).await;
    let is_taken = answer.status == 200 && answer.header("x-sentry-rate-limits").is_none();
    sent.lock().unwrap().push(Sent {
        kind,
        items,
        bytes: text.len(),
        body_bytes,
        took: started.elapsed().as_secs_f64() * 1000.0,
        late: (started - due).as_secs_f64() * 1000.0,
        refused: (!is_taken).then(|| format!("{answer:?}")),
    });
}

/// What is printed at the end, as Markdown.
#[derive(Default)]
struct Report {
    text: String,
    missed: Vec<String>,
}

/// In seconds.
const A_DAY: f64 = 86_400.0;

const MB: f64 = 1024.0 * 1024.0;

/// The value that a `part` of all values do not exceed.
fn percentile(values: impl IntoIterator<Item = f64>, part: f64) -> f64 {
    let mut values: Vec<_> = values.into_iter().collect();
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * part).round() as usize]
}

fn mean(values: impl IntoIterator<Item = f64>) -> f64 {
    let (count, sum) = values
        .into_iter()
        .fold((0.0, 0.0), |(count, sum), it| (count + 1.0, sum + it));
    sum / count
}

/// How much of one CPU was used between two samples, in percent.
fn cpu(from: &Sample, to: &Sample) -> f64 {
    let used = to.get("usage_usec") - from.get("usage_usec");
    used / 1e6 / (to.get("at") - from.get("at")) * 100.0
}

impl Report {
    fn line(&mut self, line: impl AsRef<str>) {
        writeln!(self.text, "{}", line.as_ref()).unwrap();
    }

    /// Adds whether one part of the budget is met.
    fn check(&mut self, what: &str, is_met: bool) {
        self.line(format!(
            "- {}: {what}",
            if is_met { "met" } else { "MISSED" }
        ));
        if !is_met {
            self.missed.push(what.to_owned());
        }
    }

    /// Prints it, and fails the test if anything was missed.
    fn finish(mut self, warder: &Container) {
        let log = warder.log();
        let errors: Vec<_> = log.lines().filter(|it| !it.contains("\"INFO\"")).collect();
        self.line("");
        self.check("Warder logs no warnings or errors", errors.is_empty());
        println!("{}", self.text);
        assert!(self.missed.is_empty(), "{:#?}\n{errors:#?}", self.missed);
    }

    fn load(&mut self, run: &Run) {
        let (sent, seconds) = (&run.sent, run.seconds);
        self.line("\n## Load\n");
        self.line("| | Items a second | Requests a second | KB an item | KB an item as sent | Answer, median | 95% | 99% | Longest |");
        self.line("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
        for (kind, name, expected) in [
            (Kind::Event, "Events", EVENTS_A_SECOND),
            (Kind::Logs, "Logs", LOGS_A_SECOND),
        ] {
            let sent: Vec<_> = sent.iter().filter(|it| it.kind == kind).collect();
            let items = sent.iter().map(|it| it.items).sum::<usize>();
            assert_eq!(
                items,
                expected * seconds,
                "this is not the load of the budget"
            );
            let an_item = |bytes: usize| bytes as f64 / items as f64 / 1000.0;
            let bytes = an_item(sent.iter().map(|it| it.bytes).sum());
            if kind == Kind::Event {
                assert!((38.0..42.0).contains(&bytes), "{bytes} KB an Event");
            }
            let took = |part| percentile(sent.iter().map(|it| it.took), part);
            self.line(format!(
                "| {name} | {} | {:.1} | {bytes:.2} | {:.2} | {:.1} ms | {:.1} ms | {:.1} ms | {:.1} ms |",
                items / seconds,
                sent.len() as f64 / seconds as f64,
                an_item(sent.iter().map(|it| it.body_bytes).sum()),
                took(0.5),
                took(0.95),
                took(0.99),
                took(1.0),
            ));
        }
        self.line("");
        let late = percentile(sent.iter().map(|it| it.late), 0.99);
        self.line(format!(
            "99% were sent within {late:.1} ms of when they were due.\n"
        ));
        let refused: Vec<_> = sent.iter().filter_map(|it| it.refused.as_ref()).collect();
        self.check(
            &format!(
                "nothing is refused ({} of {} requests were)",
                refused.len(),
                sent.len()
            ),
            refused.is_empty(),
        );
        if let Some(first) = refused.first() {
            self.line(format!("  The first answer: {first}"));
        }
    }

    fn backlog(&mut self, run: &Run) {
        let (samples, drained, left) = (&run.samples, run.drained, &run.left);
        let most = |name| percentile(samples.iter().map(|it| it.get(name)), 1.0);
        let oldest = most("oldest");
        self.check(
            &format!(
                "the Backlog does not keep growing: nothing waits over {LONGEST_WAIT} s (the longest was \
                {oldest:.2} s, the most {} envelopes with {:.2} MB), and it is empty {drained:.1} s after the end",
                most("waiting"),
                most("waiting_bytes") / MB,
            ),
            oldest <= LONGEST_WAIT && left.get("waiting") == 0.0,
        );
    }

    /// With `most` as the limit of the process's memory, in bytes.
    fn resources(&mut self, run: &Run, most: f64) {
        let (samples, fresh, left) = (&run.samples, &run.fresh, &run.left);
        let peak = left.get("VmHWM");
        self.check(
            &format!(
                "the process stays under {:.0} MB (its peak was {:.1} MB)",
                most / MB,
                peak / MB
            ),
            peak < most,
        );
        self.check(
            &format!(
                "nothing was killed for want of memory (the cgroup had {:.0} MB at most, with the system's file cache)",
                left.get("memory.peak") / MB
            ),
            left.get("memory.oom_kill_events") == 0.0,
        );
        self.line("\n## Over time\n");
        self.line(format!(
            "Before the load, the process had {:.1} MB: {:.1} MB anonymous and {:.1} MB of files.\n",
            fresh.get("VmRSS") / MB,
            fresh.get("RssAnon") / MB,
            (fresh.get("RssFile") + fresh.get("RssShmem")) / MB,
        ));
        self.line("| Minutes | CPU | Busiest second | Throttled | Memory, mean | Anonymous | Files | Most so far | Cgroup's cache | Envelopes waiting, mean | Most | Oldest | Written to disk | Writes | Read |");
        self.line(
            "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |",
        );
        let length = (samples.len() - 1).div_ceil(10);
        for (number, _) in samples[1..].chunks(length).enumerate() {
            let from = number * length;
            self.row(&samples[from..samples.len().min(from + length + 1)], from);
        }
        self.row(samples, 0);
    }

    fn row(&mut self, samples: &[Sample], from: usize) {
        let (first, last) = (&samples[0], &samples[samples.len() - 1]);
        let seconds = last.get("at") - first.get("at");
        let a_second = |name| (last.get(name) - first.get(name)) / seconds;
        let mean = |name| mean(samples.iter().map(|it| it.get(name)));
        let most = |name| percentile(samples.iter().map(|it| it.get(name)), 1.0);
        let busiest = samples.windows(2).map(|it| cpu(&it[0], &it[1]));
        self.line(format!(
            "| {:.1} to {:.1} | {:.1}% | {:.0}% | {:.1} ms/s | {:.1} MB | {:.1} MB | {:.1} MB | {:.1} MB | {:.0} MB | {:.2} | {} | {:.2} s | {:.2} MB/s | {:.0}/s | {:.2} MB/s |",
            from as f64 / 60.0,
            (from + samples.len() - 1) as f64 / 60.0,
            cpu(first, last),
            percentile(busiest, 1.0),
            a_second("throttled_usec") / 1000.0,
            mean("VmRSS") / MB,
            mean("RssAnon") / MB,
            (mean("RssFile") + mean("RssShmem")) / MB,
            last.get("VmHWM") / MB,
            mean("cgroup_file") / MB,
            mean("waiting"),
            most("waiting"),
            most("oldest"),
            a_second("disk_bytes") / MB,
            a_second("disk_writes"),
            a_second("disk_read") / MB,
        ));
    }

    fn alongside(&mut self, done: &DoneAlongside) {
        self.line("\n## Alongside\n");
        self.line(
            "| Page | Opened | Answer, median | Longest | Counted back to, at most | at least |",
        );
        self.line("| --- | --- | --- | --- | --- | --- |");
        let mut addresses: Vec<&str> = Vec::new();
        for opened in done.counts.iter().chain(&done.pages) {
            if !addresses.contains(&opened.address.as_str()) {
                addresses.push(&opened.address);
            }
        }
        for address in addresses {
            let opened: Vec<_> = done
                .counts
                .iter()
                .chain(&done.pages)
                .filter(|it| it.address == address)
                .collect();
            let took = |part| percentile(opened.iter().map(|it| it.took), part);
            let mut back_to: Vec<_> = opened
                .iter()
                .filter_map(|it| it.back_to.as_deref())
                .collect();
            back_to.sort_unstable();
            let whole = opened.len() - back_to.len();
            self.line(format!(
                "| `{address}` | {} | {:.0} ms | {:.0} ms | {} | {} |",
                opened.len(),
                took(0.5),
                took(1.0),
                back_to.last().map_or("-".to_owned(), |it| (*it).to_owned()),
                if whole > 0 {
                    format!("all 30 days {whole} times")
                } else {
                    back_to
                        .first()
                        .map_or("-".to_owned(), |it| (*it).to_owned())
                },
            ));
        }
        self.line("");
        for (command, took, printed) in &done.commands {
            self.line(format!(
                "`warder {command}` took {took:.1} s, and printed: {printed}"
            ));
        }
        self.line("");
        let failed: Vec<_> = done
            .counts
            .iter()
            .chain(&done.pages)
            .filter(|it| it.status != 200)
            .collect();
        self.check(
            &format!(
                "a count of Log patterns over 30 days always runs, and every page opens ({} counts, {} pages, {} failed)",
                done.counts.len(),
                done.pages.len(),
                failed.len()
            ),
            failed.is_empty() && !done.counts.is_empty() && !done.pages.is_empty(),
        );
        if let Some(first) = failed.first() {
            self.line(format!(
                "  The first: {} answered {}",
                first.address, first.status
            ));
        }
        let backup = done
            .commands
            .iter()
            .find(|(command, ..)| command == "backup");
        self.check(
            "a backup is taken while the load goes on",
            backup.is_some_and(|(_, _, printed)| printed.starts_with("Took a backup")),
        );
        if done
            .commands
            .iter()
            .any(|(command, ..)| command.starts_with("remind"))
        {
            self.check(
                "what the Extension's job sends reaches the Channel",
                done.reminded,
            );
        }
    }

    /// From what was seen of an idle server, first to last, and how long the system took to write what the load left.
    fn idle(&mut self, settled: Option<u64>, seen: &[Sample]) {
        let (from, to) = (&seen[0], &seen[seen.len() - 1]);
        let more = |name| to.get(name) - from.get(name);
        self.line("\n## Idle, after the load\n");
        self.check(
            &match settled {
                Some(0) => "the system finishes writing what the load left (all of it when it was told to)".to_owned(),
                Some(seconds) => format!(
                    "the system finishes writing what the load left (the last {seconds} s after it was told to)"
                ),
                None => format!(
                    "the system finishes writing what the load left (it still wrote after {} s)",
                    SETTLING_STEPS as u64 * IDLE_STEP
                ),
            },
            settled.is_some(),
        );
        self.line(format!(
            "Over {:.0} s, the process had {:.1} MB ({:.1} MB anonymous) and {} threads.\n",
            more("at"),
            to.get("VmRSS") / MB,
            to.get("RssAnon") / MB,
            to.get("threads"),
        ));
        self.check(
            &format!(
                "an idle server writes nothing ({} calls to write, {} bytes changed in files, {} bytes to disk)",
                more("syscw"),
                more("write_bytes"),
                more("disk_bytes")
            ),
            more("syscw") == 0.0 && more("write_bytes") == 0.0 && more("disk_bytes") == 0.0,
        );
        self.check(
            &format!(
                "an idle server uses no measurable CPU ({} µs, and its threads woke {} times)",
                more("usage_usec"),
                more("switches")
            ),
            // A thousandth of a percent.
            more("usage_usec") <= more("at") * 10.0,
        );
        // What the cgroup's writes to disk were, if the process made none: the system writes what was changed
        // before, and may count another's writes here.
        let steps = seen.windows(2).map(|pair| {
            let more = |name| pair[1].get(name) - pair[0].get(name);
            let second = pair[1].get("at") - from.get("at");
            (second, more("disk_bytes"), more("disk_writes"))
        });
        let written: Vec<_> = steps
            .filter(|(_, bytes, _)| *bytes > 0.0)
            .map(|(second, bytes, writes)| {
                format!("{bytes} bytes in {writes} writes by second {second:.0}")
            })
            .collect();
        self.line(format!(
            "\nThe cgroup's writes to disk: {}. Its files had {} bytes still to write before and {} after, with {} and {} being written. The whole system wrote {:.0} KB to disk meanwhile, and had {} pages still to write before and {} after.",
            if written.is_empty() { "none".to_owned() } else { written.join(", ") },
            from.get("cgroup_file_dirty"),
            to.get("cgroup_file_dirty"),
            from.get("cgroup_file_writeback"),
            to.get("cgroup_file_writeback"),
            more("system_pgpgout"),
            from.get("system_nr_dirty"),
            to.get("system_nr_dirty"),
        ));
    }

    /// Whether all that the load had taken was stored, leaving out the Events of the Project `besides`.
    fn stored(&mut self, run: &Run, before: &Sample, stored: &Sample, besides: Option<i64>) {
        let (sent, samples) = (&run.sent, &run.samples);
        let items = |kind| {
            let sent = sent
                .iter()
                .filter(|it| it.kind == kind && it.refused.is_none());
            sent.map(|it| it.items).sum::<usize>() as f64
        };
        let events_in = |sample: &Sample| {
            let projects = sample.starting_with("events_of_");
            let projects = projects.filter(|(id, _)| Some(id.parse().unwrap()) != besides);
            projects.map(|(_, events)| events).sum::<f64>()
        };
        let events = events_in(stored) - events_in(before);
        let logs = stored.get("logs") - before.get("logs");
        self.line("\n## Stored\n");
        self.check(
            &format!("everything that was taken is stored, once ({events} Events and {logs} Logs, beside {} Logs before)", before.get("logs")),
            events == items(Kind::Event) && logs == items(Kind::Logs),
        );
        let received = sent.iter().map(|it| it.bytes).sum::<usize>() as f64;
        let written = samples[samples.len() - 1].get("disk_bytes") - samples[0].get("disk_bytes");
        self.line(format!(
            "\nThe Events are in {} Issues. Payloads take {:.1} MB, Logs {:.1} MB, the main database {:.1} MB \
            and the Backlog's file {:.1} MB. Of {:.1} MB received, before compression, {:.1} MB were written to \
            disk.",
            stored.get("issues"),
            stored.get("payload_files") / MB,
            stored.get("log_files") / MB,
            stored.get("main_files") / MB,
            stored.get("backlog_files") / MB,
            received / MB,
            written / MB,
        ));
    }
}
