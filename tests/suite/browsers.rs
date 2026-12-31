//! Real browsers in Docker: Chromium, Firefox and WebKit, the engine of Safari. Some apply the content security policy's
//! `form-action` to the redirect after a form, too, so a form on an Extension's page that leads to another site is sent
//! there in each (ADR 0019). The scripts of a list of Issues are tried with the keyboard. And every page that the tests
//! reach is opened as it was sent, with nothing else from outside, and checked as a person on a phone or a computer, by
//! keyboard and with a screen reader, would need it (`tests/browsers/pages.mjs`). They need Docker, and the network the
//! first time, to build the image, so they run only when asked: `cargo test --locked browsers:: -- --ignored`.

use std::{collections::BTreeMap, fs, net::SocketAddr, process::Stdio};

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    handler::HandlerWithoutStateExt,
    http::{HeaderName, header},
    response::{Html, IntoResponse, Response},
};
use serde_json::json;
use tokio::{net::TcpListener, process::Command, sync::Mutex, task::JoinHandle};

use crate::{
    signing_in::{all_pages, all_pages_with},
    support::{
        browser::{Browser, Page},
        extension::{PlacesRule, TestExtension, every_place},
        mail::MailServer,
        people::{PASSWORD, set_up_in},
        sdk::{Sdk, event_id, open_until_it_shows},
        server::TestServer,
    },
};

/// The names that the browsers know Warder and the other site by.
const WARDER: &str = "warder.example.com";
const PAY: &str = "pay.example.com";

/// Serves `answer` on a port of this computer, until it is dropped.
struct Serving(JoinHandle<()>);

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn serve<H, T>(listener: TcpListener, answer: H) -> Serving
where
    H: HandlerWithoutStateExt<T>,
    T: 'static,
{
    Serving(tokio::spawn(async move {
        axum::serve(listener, answer.into_make_service())
            .await
            .unwrap();
    }))
}

/// Passes on a request to Warder at `to` as it is, and its answer.
async fn pass_on(to: SocketAddr, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let address = parts.uri.path_and_query().unwrap().as_str();
    let mut sent = client.request(parts.method, format!("http://{to}{address}"));
    for (name, value) in &parts.headers {
        if name != header::HOST {
            sent = sent.header(name, value);
        }
    }
    let body = to_bytes(body, usize::MAX).await.unwrap();
    let answer = sent.body(body).send().await.unwrap();
    let mut response = Response::builder().status(answer.status());
    for (name, value) in answer.headers() {
        let name = HeaderName::from_bytes(name.as_str().as_bytes()).unwrap();
        response = response.header(name, value.as_bytes());
    }
    let body = answer.bytes().await.unwrap();
    response.body(Body::from(body)).unwrap()
}

/// Warder, opened at `WARDER` through a port that is known before it starts, so that its base URL can have it.
struct Named {
    server: TestServer,
    base_url: &'static str,
    _front: Serving,
}

async fn named<F>(start: impl FnOnce(&'static str) -> F) -> Named
where
    F: Future<Output = TestServer>,
{
    let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let front_port = front.local_addr().unwrap().port();
    let base_url = format!("http://{WARDER}:{front_port}");
    let base_url: &'static str = Box::leak(base_url.into_boxed_str());
    let server = start(base_url).await;
    let warder = server.address();
    let _front = serve(front, move |request: Request| pass_on(warder, request)).await;
    Named {
        server,
        base_url,
        _front,
    }
}

/// The browsers of one test at a time: each starts several, and a browser that waits for a share of the processor
/// could miss the time that its test gives it.
static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());

/// Runs `script` of `tests/browsers/` in the image, as Amira, and returns what it printed.
async fn run_in_browsers(named: &Named, script: &str) -> String {
    let image = build_browsers().await;
    let _alone = ONE_AT_A_TIME.lock().await;
    // Docker Desktop and the like lead this address to the computer's own. On Linux it would be another, where nothing
    // listens.
    let (network, to) = match cfg!(target_os = "linux") {
        true => ("--network=host", "127.0.0.1"),
        false => ("--network=bridge", "host-gateway"),
    };
    let ran = Command::new("docker")
        .args(["run", "--rm", "--init", network])
        .arg(format!("--add-host={WARDER}:{to}"))
        .arg(format!("--add-host={PAY}:{to}"))
        .args(["--env", &format!("WARDER={}", named.base_url)])
        .args(["--env", "EMAIL=amira@example.com"])
        .args(["--env", &format!("PASSWORD={PASSWORD}")])
        .args([image, "node", script])
        .output()
        .await
        .unwrap();
    let printed = String::from_utf8(ran.stdout).unwrap();
    println!("{printed}");
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    printed
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_form_on_an_extensions_page_leads_to_the_site_that_it_lists_in_every_browser() {
    let paying = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pay_port = paying.local_addr().unwrap().port();
    let _paying = serve(paying, async || {
        Html("<!doctype html><title>Pay</title><h1>Paid</h1>").into_response()
    })
    .await;
    let extension = TestExtension::paying_at(&format!("http://{PAY}:{pay_port}"));
    let named = named(|base_url| TestServer::start_at_with_extension(base_url, extension)).await;
    let browser = Browser::at(named.server.url(""), named.base_url.to_owned());
    set_up_in(browser, "").await;

    let printed = run_in_browsers(&named, "forms.mjs").await;
    let paid = format!("http://{PAY}:{pay_port}/checkout");
    for name in ["chromium", "firefox", "webkit"] {
        let ended = format!("{name} ended at {paid}");
        assert!(
            printed.lines().any(|line| line == ended),
            "{name}: {printed}"
        );
        assert!(!printed.contains(&format!("{name} failed")), "{printed}");
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_keyboard_shortcuts_go_through_a_list_of_issues_and_its_preview_in_every_browser() {
    let named = named(TestServer::start_at).await;
    let browser = Browser::at(named.server.url(""), named.base_url.to_owned());
    let (mut browser, dashboard) = set_up_in(browser, "").await;
    let fields = [("name", "Checkout")];
    let project = browser.submit(&dashboard, "Create Project", &fields).await;
    let key = Sdk::new(&project).dsn.username().to_owned();
    let sdk = Sdk::with_dsn(&format!("http://{key}@{}/1", named.server.address()));
    // The one seen last comes first.
    for (number, title) in ["Alpha", "Bravo", "Charlie"].into_iter().enumerate() {
        let event = json!({ "message": title, "fingerprint": [title] });
        sdk.capture(&event_id(number + 1), &event).await;
    }
    open_until_it_shows(&mut browser, "/issues", "Alpha").await;

    let printed = run_in_browsers(&named, "issues.mjs").await;
    for name in ["chromium", "firefox", "webkit"] {
        let saw: Vec<_> = printed
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{name}: ")))
            .collect();
        assert_eq!(
            saw,
            [
                "shortcuts are listed",
                "j goes to Charlie",
                "j goes to Bravo",
                "k goes to Charlie",
                "Enter shows the preview of Charlie",
                "the status says Preview: Charlie",
                "the list stays",
                "the focus stays on Charlie",
                "x selects 1",
                "j in the search field types j",
            ],
            "{printed}"
        );
    }
}

/// Builds the image of the browsers, once it changed.
async fn build_browsers() -> &'static str {
    let image = "warder-browsers";
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/browsers");
    let built = Command::new("docker")
        .args(["build", "--quiet", "--tag", image, folder])
        .stdout(Stdio::null())
        .status();
    assert!(built.await.expect("Docker is there").success());
    image
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn every_page_works_on_a_phone_by_keyboard_light_and_dark_and_without_javascript() {
    let image = build_browsers().await;
    // One Organisation, with a mail server; one with something in every place of the core's pages and without; and many,
    // with both.
    let mut mail = MailServer::start();
    let one = TestServer::start_with_mail(&mail).await;
    let mut pages = Vec::new();
    let mut add = |server: &TestServer, sent: Vec<Page>| {
        let port = server.address().port();
        pages.extend(sent.into_iter().map(|page| {
            let headers = page.headers.iter().map(|(name, value)| {
                (name.as_str().to_owned(), value.to_str().unwrap().to_owned())
            });
            let headers: BTreeMap<_, _> = headers.collect();
            json!({
                "port": port, "address": page.address, "status": page.status, "headers": headers, "html": page.html,
            })
        }));
    };
    add(&one, all_pages(&one, Some(&mut mail)).await);
    let filled = TestExtension::new();
    filled.fill(PlacesRule::AreNow(every_place()));
    // With an Installation key, so that Settings has the form for a mail server.
    let filled = TestServer::start_with_key(&"k".repeat(64), filled).await;
    add(&filled, all_pages(&filled, None).await);
    let many = TestExtension::of_many();
    many.fill(PlacesRule::AreNow(every_place()));
    let server = TestServer::start_with_mail_and_extension(&mail, many.clone()).await;
    add(
        &server,
        all_pages_with(&server, Some(&mut mail), Some(&many)).await,
    );
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("pages.json"), json!(pages).to_string()).unwrap();

    // Each server answers for its own pages' files, which are the same in all three.
    let (network, to) = match cfg!(target_os = "linux") {
        true => ("--network=host", "127.0.0.1"),
        false => ("--network=bridge", "host-gateway"),
    };
    let mut command = Command::new("docker");
    command
        .args(["run", "--rm", "--init", network])
        .arg(format!("--add-host={WARDER}:{to}"))
        .arg(format!("--volume={}:/work:ro", work.path().display()))
        .args(["--env", &format!("WARDER={WARDER}")])
        .args(["--env", "PAGES=/work/pages.json"]);
    // To look at them: a picture of each page in each browser, and the pages as they were sent.
    if let Ok(shots) = std::env::var("WARDER_SHOTS") {
        fs::create_dir_all(&shots).unwrap();
        fs::copy(
            work.path().join("pages.json"),
            format!("{shots}/pages.json"),
        )
        .unwrap();
        command
            .arg(format!("--volume={shots}:/shots"))
            .args(["--env", "SHOTS=/shots"]);
    }
    // Only one pass, such as `webkit-phone-light`.
    if let Ok(only) = std::env::var("WARDER_ONLY") {
        command.args(["--env", &format!("ONLY={only}")]);
    }
    // Only the pages whose address has this.
    if let Ok(address) = std::env::var("WARDER_ADDRESS") {
        command.args(["--env", &format!("ADDRESS={address}")]);
    }
    let alone = ONE_AT_A_TIME.lock().await;
    let ran = command
        .args([image, "node", "pages.mjs"])
        .output()
        .await
        .unwrap();
    drop(alone);
    let printed = String::from_utf8(ran.stdout).unwrap();
    assert!(
        ran.status.success(),
        "{printed}{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let problems: Vec<_> = printed
        .lines()
        .filter_map(|line| line.strip_prefix("problem: "))
        .collect();
    assert!(
        problems.is_empty(),
        "{} problems:\n{}",
        problems.len(),
        problems.join("\n")
    );
    assert!(printed.contains(" pages, 0 problems"), "{printed}");
}
