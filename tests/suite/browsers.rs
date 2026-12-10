//! Real browsers in Docker: Chromium, Firefox and WebKit, the engine of Safari. Some apply the content security policy's
//! `form-action` to the redirect after a form, too, so a form on an Extension's page that leads to another site is sent
//! there in each (ADR 0019). They need Docker, and the network the first time, so they run only when asked:
//! `cargo test --locked browsers:: -- --ignored`.

use std::{net::SocketAddr, process::Stdio};

use axum::{
    body::{Body, to_bytes},
    extract::Request,
    handler::HandlerWithoutStateExt,
    http::{HeaderName, header},
    response::{Html, IntoResponse, Response},
};
use tokio::{net::TcpListener, process::Command, task::JoinHandle};

use crate::support::{
    browser::Browser,
    extension::TestExtension,
    people::{PASSWORD, set_up_in},
    server::TestServer,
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

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_form_on_an_extensions_page_leads_to_the_site_that_it_lists_in_every_browser() {
    let image = "warder-browsers";
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/browsers");
    let built = Command::new("docker")
        .args(["build", "--quiet", "--tag", image, folder])
        .stdout(Stdio::null())
        .status();
    assert!(built.await.expect("Docker is there").success());

    // Warder is opened through a port that is known before it starts, so that its base URL can have it.
    let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let front_port = front.local_addr().unwrap().port();
    let paying = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pay_port = paying.local_addr().unwrap().port();
    let _paying = serve(paying, async || {
        Html("<!doctype html><title>Pay</title><h1>Paid</h1>").into_response()
    })
    .await;
    let extension = TestExtension::paying_at(&format!("http://{PAY}:{pay_port}"));
    let base_url = format!("http://{WARDER}:{front_port}");
    let base_url: &'static str = Box::leak(base_url.into_boxed_str());
    let server = TestServer::start_at_with_extension(base_url, extension).await;
    let warder = server.address();
    let _front = serve(front, move |request: Request| pass_on(warder, request)).await;
    let browser = Browser::at(server.url(""), base_url.to_owned());
    set_up_in(browser, "").await;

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
        .args(["--env", &format!("WARDER={base_url}")])
        .args(["--env", "EMAIL=amira@example.com"])
        .args(["--env", &format!("PASSWORD={PASSWORD}")])
        .arg(image)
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
