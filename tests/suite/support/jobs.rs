//! A scheduled job that checks in, and what its page says about its runs.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use jiff::Timestamp;
use rusqlite::Connection;
use serde_json::{Value, json};
use warder::extension::Extension;

use super::{
    PATIENCE,
    browser::{Browser, Page},
    people::set_up,
    sdk::{Sdk, create_project, open_until_listed},
    server::TestServer,
};

pub const LIST: &str = "/projects/1/cron-monitors";

pub const DAILY: &str = "@daily";

/// A Check-in of the job `backup`, with `more` in it.
pub fn check_in(status: &str, more: &Value) -> Value {
    let mut check_in = json!({ "monitor_slug": "backup", "status": status });
    let more = more.as_object().unwrap().clone();
    check_in.as_object_mut().unwrap().extend(more);
    check_in
}

pub fn crontab(value: &str) -> Value {
    json!({ "schedule": { "type": "crontab", "value": value } })
}

/// A Project with a job that runs daily, which has no run yet.
pub struct Job {
    pub server: TestServer,
    pub browser: Browser,
    pub sdk: Sdk,
    /// The settings that it sends.
    config: Value,
    markers: usize,
}

impl Job {
    pub async fn new() -> Self {
        Self::with(crontab(DAILY)).await
    }

    /// One that sends the settings in `config`.
    pub async fn with(config: Value) -> Self {
        Self::on(TestServer::start().await, config).await
    }

    /// The same, on a binary built on the core with `extension`, which holds one Organisation.
    pub async fn built_with(extension: Arc<dyn Extension>) -> Self {
        let server = TestServer::start_with_extension(extension).await;
        Self::on(server, crontab(DAILY)).await
    }

    async fn on(server: TestServer, config: Value) -> Self {
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        Self {
            server,
            browser,
            sdk,
            config,
            markers: 0,
        }
    }

    /// Sends a Check-in of the job, which also has its schedule.
    pub async fn send(&self, status: &str, more: Value) {
        let mut check_in = check_in(status, &more);
        check_in["monitor_config"] = self.config.clone();
        self.sdk.check_in(&check_in).await;
    }

    pub fn pass(&self, seconds: u64) {
        self.server.clock.advance(Duration::from_secs(seconds));
    }

    /// Returns once something in the server waits for `time`.
    pub async fn until_waiting_for(&self, time: Timestamp) {
        self.server.until_waiting_for(time).await;
    }

    /// Returns once processing has failed and waits for a second.
    pub async fn until_processing_failed(&self) {
        let again = self.server.clock.now() + Duration::from_secs(1);
        self.until_waiting_for(again).await;
    }

    /// Returns once all Check-ins that were sent before are recorded, as those of one Project keep their order.
    pub async fn until_recorded(&mut self) {
        self.markers += 1;
        let slug = format!("marker-{}", self.markers);
        let marker = json!({
            "monitor_slug": slug, "status": "ok", "monitor_config": crontab(DAILY),
        });
        self.sdk.check_in(&marker).await;
        open_until_listed(&mut self.browser, LIST, &slug).await;
    }

    /// The page of the job, once all is recorded.
    pub async fn page(&mut self) -> Page {
        self.until_recorded().await;
        let list = self.browser.open(LIST).await;
        let link = list.link_of_row("backup").expect("it is in the list");
        self.browser.open(&link).await
    }

    /// Its runs in `production`, the last first, each with its time of day, its result and how long it took.
    pub async fn runs(&mut self) -> Vec<String> {
        runs(&self.page().await, "production")
    }
}

/// The settings on the page of a Cron Monitor, each with its name and value, without the forms to change them.
pub fn settings(page: &Page) -> String {
    page.cron_settings()
}

/// How a server ends.
#[derive(Clone, Copy)]
pub enum End {
    Stop,
    Crash,
}

/// Each run in the table, as when it was expected, the result, the start and how long it took. Of the dates, only the
/// time of day is left if they are on `day`.
fn cells(page: &Page, environment: &str, day: &str) -> Vec<[String; 4]> {
    let runs = page.runs(environment);
    let runs = runs.unwrap_or_else(|| panic!("no runs in {environment}: {}", page.html));
    let short = |text: String| text.replace(&format!("{day}, "), "").replace(" UTC", "");
    let runs = runs.into_iter();
    runs.map(|run| [run.expected, run.result, run.started, run.took].map(short))
        .collect()
}

pub fn runs(page: &Page, environment: &str) -> Vec<String> {
    let cells = cells(page, environment, "1 Jan 2030").into_iter();
    cells
        .map(|[_, result, started, took]| format!("{started} {result} {took}"))
        .collect()
}

impl Job {
    /// Waits until the next run is expected at `next`, and the runs in `environment` are these, the last first. Each has
    /// when it was expected, its result, when it started and how long it took.
    pub async fn until(&mut self, environment: &str, next: &str, runs: &[&str]) {
        let started = Instant::now();
        loop {
            let list = self.browser.open(LIST).await;
            let mut seen = None;
            if let Some(link) = list.link_of_row("backup") {
                let address = format!("{link}?environment={environment}");
                let page = self.browser.open(&address).await;
                if page.status == 200 {
                    let shown = page.html.split_once("Next run expected ");
                    let shown = shown.map_or("", |(_, next)| next.split('<').next().unwrap());
                    let shown = shown.replace("1 Jan 2030, ", "").replace(" UTC", "");
                    let rows = cells(&page, environment, "1 Jan 2030");
                    let rows: Vec<_> = rows.iter().map(|row| row.join(" | ")).collect();
                    if shown == next && rows == runs {
                        return;
                    }
                    seen = Some((shown, rows));
                }
            }
            assert!(
                started.elapsed() < PATIENCE,
                "not {next:?} and {runs:#?}, but {seen:#?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The server ends, and another one goes on after so many seconds.
    pub async fn down(self, end: End, seconds: u64) -> Self {
        let Self {
            server, browser, ..
        } = self;
        let stopped = match end {
            End::Stop => server.stop().await,
            End::Crash => server.crash().await,
        };
        stopped.clock.advance(Duration::from_secs(seconds));
        let server = stopped.start().await;
        let mut browser = browser.on(&server);
        let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
        Self {
            server,
            browser,
            sdk,
            config: self.config,
            markers: self.markers,
        }
    }

    /// Everything that was judged, in that order, each with the time of day. No page shows all of it.
    pub fn judgements(&self) -> Vec<String> {
        let main = Connection::open(self.server.data_dir().join("warder.sqlite3")).unwrap();
        let mut query = main
            .prepare(
                "SELECT judgement || ' ' || strftime('%H:%M:%S', judged_at / 1000, 'unixepoch')
                FROM judgements JOIN cron_environments ON cron_environments.id = cron_environment_id
                JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
                WHERE project_id = 1 AND slug = 'backup' ORDER BY judgements.id",
            )
            .unwrap();
        let judgements = query.query_map([], |row| row.get(0)).unwrap();
        judgements.collect::<Result<_, _>>().unwrap()
    }
}
