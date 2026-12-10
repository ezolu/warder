//! Runs an application of `tests/sdks` in Docker, against a Warder in the test's process, and records
//! what its SDK sends on the way there.

use std::{
    env,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::to_bytes,
    extract::Request,
    handler::HandlerWithoutStateExt,
    http::{HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::TcpListener,
    process::{Child, ChildStdin, ChildStdout, Command},
    task::JoinHandle,
    time::timeout,
};

use super::{
    captures::{App, Captured, KEY, Step},
    sdk::{Answer, Sdk},
};

/// The name that the applications know Warder by.
const HOST: &str = "warder.example.com";

/// How long a step may take. Some wait for what SDKs send only now and then.
const STEP: Duration = Duration::from_secs(60);

/// How the application starts its SDK.
#[derive(Clone, Copy)]
pub enum Mode<'a> {
    /// With the DSN, the Release and the Environment.
    Plain,
    /// With everything else that the SDK can send, too.
    Everything,
    /// The same, but Warder's answers reach the SDK without the limits in them. Otherwise the first
    /// one would keep it from sending the rest.
    EverythingWithoutLimits,
    /// With the code that a Project's settings show.
    Snippet(&'a str),
}

/// One request, and what Warder answered.
pub struct Exchange {
    pub request: Captured,
    pub answer: Answer,
}

#[derive(Clone)]
struct Recorder {
    to: Sdk,
    /// Whether the SDK gets to know what it is to stop sending.
    tells_limits: bool,
    step: Arc<Mutex<Step>>,
    exchanges: Arc<Mutex<Vec<Exchange>>>,
}

impl Recorder {
    async fn pass_on(self, request: Request) -> Response {
        let step = *self.step.lock().unwrap();
        let (parts, body) = request.into_parts();
        let headers = parts.headers.iter();
        let request = Captured {
            step,
            method: parts.method.to_string(),
            address: parts.uri.to_string(),
            headers: headers
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
                .collect(),
            body: to_bytes(body, usize::MAX).await.unwrap().into(),
        };
        let answer = request.send(&self.to).await;
        let status = StatusCode::from_u16(answer.status).unwrap();
        let mut response = (status, answer.body.clone()).into_response();
        for (name, value) in &answer.headers {
            if name == "x-sentry-rate-limits" && !self.tells_limits {
                continue;
            }
            if !["connection", "content-length", "transfer-encoding"].contains(&name.as_str()) {
                let name: HeaderName = name.parse().unwrap();
                response
                    .headers_mut()
                    .insert(name, HeaderValue::from_str(value).unwrap());
            }
        }
        self.exchanges
            .lock()
            .unwrap()
            .push(Exchange { request, answer });
        response
    }
}

/// What tells this computer and whoever uses it from others, in lower case. No capture may hold it.
pub async fn this_computer() -> Vec<String> {
    let mut names = vec![
        env!("CARGO_MANIFEST_DIR").to_owned(),
        rustix::system::uname()
            .nodename()
            .to_str()
            .unwrap()
            .to_owned(),
    ];
    names.extend(
        ["HOME", "USER"]
            .into_iter()
            .filter_map(|name| env::var(name).ok()),
    );
    let docker = Command::new("docker")
        .args([
            "info",
            "--format",
            "{{.Name}}\n{{.KernelVersion}}\n{{.MemTotal}}",
        ])
        .output()
        .await
        .expect("Docker is there");
    assert!(docker.status.success());
    let docker = String::from_utf8(docker.stdout).unwrap();
    names.extend(docker.lines().map(str::to_owned));
    // Nothing shorter says much, and `root` is in every container.
    names.retain(|name| name.len() > 3 && name != "root");
    names.iter().map(|name| name.to_lowercase()).collect()
}

/// An application that runs. It ends when this is dropped, because its standard input does.
pub struct Running {
    name: String,
    recorder: Recorder,
    recording: JoinHandle<()>,
    _container: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    /// What it printed besides the words that it says when it is ready, and not taken yet.
    printed: Vec<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.recording.abort();
    }
}

impl Running {
    /// Builds the application and starts it. What it sends goes to the Project of `to`.
    pub async fn start(app: &App, mode: Mode<'_>, to: &Sdk) -> Self {
        let image = format!("warder-sdk-{}", app.name);
        let built = Command::new("docker")
            .args(["build", "--quiet", "--tag", &image, "--file"])
            .arg(app.folder.join("Dockerfile"))
            .arg(app.folder.parent().unwrap())
            .stdout(Stdio::null())
            .status();
        assert!(built.await.expect("Docker is there").success(), "{image}");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorder = Recorder {
            to: to.clone(),
            tells_limits: !matches!(mode, Mode::EverythingWithoutLimits),
            step: Arc::new(Mutex::new(Step::Start)),
            exchanges: Arc::default(),
        };
        let pass_on = {
            let recorder = recorder.clone();
            move |request: Request| recorder.clone().pass_on(request)
        };
        let recording = tokio::spawn(async move {
            axum::serve(listener, pass_on.into_make_service())
                .await
                .unwrap();
        });

        let dsn = format!("http://{KEY}@{HOST}:{port}/1");
        let (mode, snippet) = match mode {
            Mode::Plain => ("plain", String::new()),
            Mode::Everything | Mode::EverythingWithoutLimits => ("everything", String::new()),
            Mode::Snippet(code) => ("snippet", code.replace(to.dsn.as_str(), &dsn)),
        };
        // Docker Desktop and the like lead this address to the computer's own. On Linux it would be
        // another, where nothing listens.
        let network = if cfg!(target_os = "linux") {
            [
                "--network=host".to_owned(),
                format!("--add-host={HOST}:127.0.0.1"),
            ]
        } else {
            [
                "--network=bridge".to_owned(),
                format!("--add-host={HOST}:host-gateway"),
            ]
        };
        let mut container = Command::new("docker")
            .args(["run", "--rm", "--init", "--interactive"])
            // SDKs send the name of the computer.
            .arg("--hostname=shop")
            .args(network)
            .args(["--env", &format!("DSN={dsn}")])
            .args(["--env", &format!("MODE={mode}")])
            .args(["--env", &format!("SNIPPET={snippet}")])
            .arg(&image)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = container.stdin.take().unwrap();
        let output = BufReader::new(container.stdout.take().unwrap()).lines();
        let mut running = Self {
            name: app.name.clone(),
            recorder,
            recording,
            _container: container,
            input,
            output,
            printed: Vec::new(),
        };
        running.wait_for(|line| line == "ready").await;
        running
    }

    /// Returns what the SDK sent by itself when it started.
    pub fn started(&self) -> Vec<Exchange> {
        std::mem::take(&mut self.recorder.exchanges.lock().unwrap())
    }

    /// Asks for `step`, and returns what the SDK sent for it, and what it was answered.
    pub async fn take(&mut self, step: Step) -> Vec<Exchange> {
        *self.recorder.step.lock().unwrap() = step;
        let name = serde_json::to_value(step).unwrap();
        let line = format!("{}\n", name.as_str().unwrap());
        self.input.write_all(line.as_bytes()).await.unwrap();
        self.wait_for(|line| line == "done").await;
        std::mem::take(&mut self.recorder.exchanges.lock().unwrap())
    }

    /// Returns what the application printed besides `ready` and `done` since this was last asked.
    pub fn printed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.printed)
    }

    /// Waits until the application prints a line with `text` in it, if it has not yet, and takes that
    /// line and those before it.
    pub async fn wait_until_printed(&mut self, text: &str) {
        match self.printed.iter().position(|line| line.contains(text)) {
            Some(found) => drop(self.printed.drain(..=found)),
            None => {
                self.wait_for(|line| line.contains(text)).await;
                self.printed.clear();
            }
        }
    }

    /// Waits until the application prints a line that `is_it`, and keeps and passes on what else it
    /// prints.
    async fn wait_for(&mut self, is_it: impl Fn(&str) -> bool) {
        loop {
            let line = timeout(STEP, self.output.next_line()).await;
            let line = line.unwrap_or_else(|_| panic!("{} takes too long", self.name));
            match line.unwrap() {
                Some(line) if is_it(&line) => return,
                Some(line) => {
                    println!("{}: {line}", self.name);
                    self.printed.push(line);
                }
                None => panic!("{} ended", self.name),
            }
        }
    }
}
