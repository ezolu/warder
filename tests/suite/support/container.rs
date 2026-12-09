//! Runs the release build in Docker, with hard limits, and watches it from outside them.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
    time::timeout,
};

use super::soon;

/// The address that people open. Nothing needs to find it: the tests know where the container is.
pub const BASE_URL: &str = "http://warder.example.com";

/// What Docker may give the container.
pub struct Limits {
    pub cpus: f64,
    pub megabytes: usize,
}

/// A `warder` in a container, with a volume of its own for its data. Dropping it removes both.
pub struct Container {
    id: String,
    volume: String,
    /// Where it can be reached from here.
    pub url: String,
}

/// Runs `docker`, and returns what it printed.
pub fn docker(arguments: &[&str]) -> String {
    let output = Command::new("docker")
        .args(arguments)
        .stderr(Stdio::inherit())
        .output()
        .expect("Docker is there");
    assert!(output.status.success(), "docker {arguments:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Builds `warder`, from the Dockerfile that builds releases, with the Rust version of this repository, or the
/// `observer` of `tests/budget/Dockerfile`.
fn build(target: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let toolchain = include_str!("../../../rust-toolchain.toml");
    let mut lines = toolchain.lines();
    let rust = lines
        .find_map(|line| line.strip_prefix("channel = "))
        .unwrap();
    let image = format!("warder-budget-{target}");
    docker(&[
        "build",
        "--quiet",
        "--build-arg",
        &format!("RUST={}", rust.trim_matches('"')),
        "--file",
        root.join(match target {
            "warder" => "Dockerfile",
            _ => "tests/budget/Dockerfile",
        })
        .to_str()
        .unwrap(),
        "--target",
        target,
        "--tag",
        &image,
        root.to_str().unwrap(),
    ]);
    image
}

impl Container {
    /// Builds the binary as releases are, and starts it.
    pub async fn start(limits: Option<&Limits>) -> Self {
        let volume = docker(&["volume", "create"]);
        Self::start_on(volume, limits).await
    }

    /// Stops it, and starts it again on the same data with other limits.
    pub async fn restart(mut self, limits: Option<&Limits>) -> Self {
        docker(&["stop", &self.id]);
        docker(&["rm", &self.id]);
        // Nothing is left for `drop` to remove.
        self.id.clear();
        Self::start_on(std::mem::take(&mut self.volume), limits).await
    }

    async fn start_on(volume: String, limits: Option<&Limits>) -> Self {
        let image = build("warder");
        let limits = limits.map(|limits| {
            let memory = limits.megabytes;
            [
                // One processor, as on the smallest servers, and not a share of each.
                "--cpuset-cpus=0".to_owned(),
                format!("--cpus={}", limits.cpus),
                format!("--memory={memory}m"),
                // With the memory, so there is no swap.
                format!("--memory-swap={memory}m"),
            ]
        });
        let base_url = format!("--env=BASE_URL={BASE_URL}");
        let mount = format!("--volume={volume}:/storage");
        let mut arguments = vec![
            "run",
            "--detach",
            "--env=DATA_DIR=/storage",
            "--env=LISTEN_ADDR=0.0.0.0:3000",
            &base_url,
            &mount,
            "--publish=127.0.0.1::3000",
        ];
        arguments.extend(limits.iter().flatten().map(String::as_str));
        arguments.push(&image);
        let id = docker(&arguments);
        let mut container = Self {
            id,
            volume,
            url: String::new(),
        };
        let port = docker(&["port", &container.id, "3000/tcp"]);
        container.url = format!("http://{port}");
        let client = reqwest::Client::new();
        let up = async {
            loop {
                let answer = client.get(format!("{}/up", container.url)).send().await;
                if answer.is_ok_and(|it| it.status() == 200) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        soon(up).await;
        container
    }

    /// Everything that Warder logged.
    pub fn log(&self) -> String {
        docker(&["logs", &self.id])
    }

    /// Starts to watch it, from a container without limits.
    pub fn observe(&self) -> Observer {
        let image = build("observer");
        let mut child = tokio::process::Command::new("docker")
            .args(["run", "--rm", "--interactive", "--cgroupns=host"])
            .arg(format!("--pid=container:{}", self.id))
            .arg(format!("--volume={}:/storage", self.volume))
            .arg(image)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Observer {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()).lines(),
            _child: child,
        }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        if self.id.is_empty() {
            return;
        }
        let remove = |arguments: &[&str]| {
            let docker = Command::new("docker").args(arguments).output();
            docker.is_ok_and(|it| it.status.success())
        };
        remove(&["rm", "--force", &self.id]);
        // An observer that just ends may still have it.
        for _ in 0..50 {
            if remove(&["volume", "rm", &self.volume]) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        eprintln!("the Docker volume {} is left over", self.volume);
    }
}

/// Numbers by their names, as `tests/budget/observe` prints them.
#[derive(Clone, Debug)]
pub struct Sample(HashMap<String, f64>);

impl Sample {
    #[track_caller]
    pub fn get(&self, name: &str) -> f64 {
        *self
            .0
            .get(name)
            .unwrap_or_else(|| panic!("no {name} in {self:?}"))
    }
}

/// Runs `tests/budget/observe`, which ends with its input.
pub struct Observer {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    _child: Child,
}

impl Observer {
    /// Asks for one of the answers that `tests/budget/observe` lists.
    pub async fn ask(&mut self, what: &str) -> Sample {
        self.input
            .write_all(format!("{what}\n").as_bytes())
            .await
            .unwrap();
        // To count the Logs of a whole day takes a while.
        let line = timeout(Duration::from_secs(600), self.output.next_line());
        let line = line.await.expect("the observer answers").unwrap();
        let line = line.expect("the observer runs as long as Warder");
        let pairs = line.split_whitespace().map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or_else(|| panic!("{line}"));
            // What cgroups say where there is no limit.
            let value = if value == "max" { "inf" } else { value };
            let value = value.parse().unwrap_or_else(|_| panic!("{line}"));
            (name.to_owned(), value)
        });
        Sample(pairs.collect())
    }
}
