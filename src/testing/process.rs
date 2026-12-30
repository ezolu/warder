//! Runs the built binary as a process.

use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::mpsc,
    thread,
    time::Instant,
};

use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

use super::{PATIENCE, SETUP_CODE, soon};

/// A built binary: `warder`, or one built on the core. A test of the same package finds it with
/// `env!("CARGO_BIN_EXE_<name>")`.
#[derive(Clone, Debug)]
pub struct Executable(PathBuf);

impl Executable {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self(path.into())
    }

    /// Starts the server on `data_dir` and a free port, and waits until it listens.
    pub fn start(&self, data_dir: &Path) -> WarderProcess {
        self.start_with(data_dir, &[])
    }

    /// The same, with more settings in its environment.
    pub fn start_with(&self, data_dir: &Path, settings: &[(&str, &str)]) -> WarderProcess {
        let mut warder = WarderProcess::spawn(&self.0, data_dir, settings);
        warder.until_logged("listening");
        warder
    }

    /// Starts the server on `data_dir` when it is expected to refuse, and waits for it to exit.
    pub fn start_refused(&self, data_dir: &Path, settings: &[(&str, &str)]) -> Exited {
        WarderProcess::spawn(&self.0, data_dir, settings).wait()
    }

    /// Runs it with `arguments` as a command on `data_dir`, and waits for it to exit.
    pub async fn command(
        &self,
        data_dir: &Path,
        arguments: &[&str],
        settings: &[(&str, &str)],
    ) -> Output {
        let running = tokio::process::Command::new(&self.0)
            .args(arguments)
            .env_clear()
            .env("DATA_DIR", data_dir)
            .envs(settings.iter().copied())
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        soon(running).await.unwrap()
    }
}

/// A running server of an [`Executable`]. Dropping it kills it.
pub struct WarderProcess {
    child: Child,
    lines: mpsc::Receiver<String>,
    address: String,
    /// Empty unless it serves TLS itself.
    plain_address: String,
    log: Vec<Value>,
}

/// A server of an [`Executable`] that has exited.
pub struct Exited {
    pub status: ExitStatus,
    /// Every line it logged, from its start.
    pub log: Vec<Value>,
}

impl WarderProcess {
    fn spawn(binary: &Path, data_dir: &Path, settings: &[(&str, &str)]) -> Self {
        let mut command = Command::new(binary);
        // The developer's own settings must not reach the test.
        command.env_clear();
        // With it, Warder never serves TLS itself.
        if !settings.iter().any(|(name, _)| *name == "TLS_LISTEN_ADDR") {
            command.env("LISTEN_ADDR", "127.0.0.1:0");
        }
        let mut child = command
            .env("DATA_DIR", data_dir)
            .env("SETUP_CODE", SETUP_CODE)
            .envs(settings.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Read all the time, so that the process never blocks on a full pipe.
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in stdout.lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines,
            address: String::new(),
            plain_address: String::new(),
            log: Vec::new(),
        }
    }

    /// Waits until it logs `message`, also if it has logged it already.
    pub fn until_logged(&mut self, message: &str) {
        self.until_logged_times(message, 1);
    }

    /// Waits until it has logged `message` `times` times in all.
    pub fn until_logged_times(&mut self, message: &str, times: usize) {
        #[expect(
            clippy::disallowed_methods,
            reason = "a process runs on the system's clock"
        )]
        let started = Instant::now();
        while self
            .log
            .iter()
            .filter(|entry| entry["fields"]["message"] == message)
            .count()
            < times
        {
            let left = PATIENCE.saturating_sub(started.elapsed());
            let line = self.lines.recv_timeout(left);
            let line =
                line.unwrap_or_else(|error| panic!("no {message:?} ({error}): {:#?}", self.log));
            self.record(&line);
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    /// Where it takes plain HTTP requests when it serves TLS itself.
    pub fn plain_address(&self) -> &str {
        &self.plain_address
    }

    /// The most memory the process has had so far, in KB. Only Linux says.
    pub fn most_memory(&self) -> Option<usize> {
        let status = format!("/proc/{}/status", self.child.id());
        let status = fs::read_to_string(status).ok()?;
        let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
        line?.trim().strip_suffix(" kB")?.parse().ok()
    }

    /// How many files with `part` in their path the process has open. Only Linux says.
    pub fn open_files(&self, part: &str) -> Option<usize> {
        let files = fs::read_dir(format!("/proc/{}/fd", self.child.id())).ok()?;
        let paths = files.filter_map(|file| fs::read_link(file.ok()?.path()).ok());
        let found = paths.filter(|path| path.to_string_lossy().contains(part));
        Some(found.count())
    }

    /// Asks the server to stop, as systemd and Docker do, and waits until it has.
    pub fn stop(self) -> Exited {
        self.signal(Signal::TERM);
        self.wait()
    }

    /// Kills the server without warning, as a crash or a power cut would.
    pub fn kill(self) -> Exited {
        self.signal(Signal::KILL);
        self.wait()
    }

    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.child), signal).unwrap();
    }

    /// Waits until the process has exited by itself or from a signal already sent.
    pub fn wait(mut self) -> Exited {
        #[expect(
            clippy::disallowed_methods,
            reason = "a process runs on the system's clock"
        )]
        let started = Instant::now();
        // Its output ends when it exits.
        loop {
            match self
                .lines
                .recv_timeout(PATIENCE.saturating_sub(started.elapsed()))
            {
                Ok(line) => self.record(&line),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("still running: {:#?}", self.log)
                }
            }
        }
        Exited {
            status: self.child.wait().unwrap(),
            log: std::mem::take(&mut self.log),
        }
    }

    /// How often each of the process's threads has slept and how much the process has written,
    /// to files or anywhere else. It stays the same only while the process does nothing at all.
    /// Only Linux says, so elsewhere this is empty.
    pub fn activity(&self) -> Vec<String> {
        let process = Path::new("/proc").join(self.child.id().to_string());
        if cfg!(not(target_os = "linux")) {
            return Vec::new();
        }
        let mut activity = Vec::new();
        let mut keep = |file: &Path, name: &str| {
            let text = fs::read_to_string(file).unwrap();
            let line = text.lines().find(|line| line.starts_with(name)).unwrap();
            activity.push(format!("{}: {line}", file.display()));
        };
        keep(&process.join("io"), "syscw:");
        for thread in fs::read_dir(process.join("task")).unwrap() {
            let status = thread.unwrap().path().join("status");
            keep(&status, "voluntary_ctxt_switches:");
        }
        activity
    }

    fn record(&mut self, line: &str) {
        let entry: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("log line is not JSON ({error}): {line}"));
        // A server that took the data directory back listens again, on another port if it was given any.
        if entry["fields"]["message"] == "listening" {
            let address = |name: &str| entry["fields"][name].as_str().unwrap_or_default();
            self.plain_address = address("redirects_from").to_owned();
            self.address = address("address").to_owned();
        }
        self.log.push(entry);
    }
}

impl Drop for WarderProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Exited {
    /// How many times it logged `message`.
    pub fn logged(&self, message: &str) -> usize {
        self.log
            .iter()
            .filter(|entry| entry["fields"]["message"] == message)
            .count()
    }
}
