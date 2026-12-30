//! ONCE in Docker, as far as it concerns the image: what version 0.3.4 of ONCE does with an application's container,
//! its volume and its hooks, as its source has it (github.com/basecamp/once, `internal/docker/application.go` and
//! `application_backup.go`). Its proxy stands in for none of that, so it is not here: each container's port 80 is
//! published instead, and a deploy waits for `/up` there as the proxy would.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use super::{
    container::docker,
    linux::{arch, release},
    people::SETUP_CODE,
};

/// The name of the host that ONCE serves Warder at.
pub const HOST: &str = "warder.example.test";

/// The image, built as the release workflow builds it: from the binary of a release.
pub fn image() -> &'static str {
    static IMAGE: OnceLock<String> = OnceLock::new();
    IMAGE.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let image = "warder-once-test".to_owned();
        // Docker reads every stage, also those that the binary of the release takes the place of.
        let toolchain = include_str!("../../../rust-toolchain.toml");
        let rust = toolchain
            .lines()
            .find_map(|line| line.strip_prefix("channel = "));
        docker(&[
            "build",
            "--quiet",
            &format!("--build-arg=RUST={}", rust.unwrap().trim_matches('"')),
            &format!("--platform=linux/{}", arch()),
            &format!("--build-context=release={}", release().display()),
            "--target=once",
            &format!("--tag={image}"),
            root.to_str().unwrap(),
        ]);
        image
    })
}

/// What the Operator set in ONCE for the application.
#[derive(Clone, Default)]
pub struct Settings {
    pub disable_tls: bool,
    /// The settings of the Email screen: server, port, username, password and from address.
    pub smtp: Option<[String; 5]>,
    /// What the Operator adds with `--env`.
    pub env: Vec<(String, String)>,
}

impl Settings {
    /// The environment of the container, as `BuildEnv` makes it.
    fn env(&self) -> Vec<String> {
        let mut env = vec![
            format!("SECRET_KEY_BASE={}", "5".repeat(64)),
            "VAPID_PUBLIC_KEY=public".to_owned(),
            "VAPID_PRIVATE_KEY=private".to_owned(),
        ];
        let scheme = match self.disable_tls {
            true => {
                env.push("DISABLE_SSL=true".to_owned());
                "http"
            }
            false => "https",
        };
        env.push(format!("BASE_URL={scheme}://{HOST}"));
        env.push(format!("SETUP_CODE={SETUP_CODE}"));
        if let Some([server, port, username, password, from]) = &self.smtp {
            env.push(format!("SMTP_ADDRESS={server}"));
            env.push(format!("SMTP_PORT={port}"));
            env.push(format!("SMTP_USERNAME={username}"));
            env.push(format!("SMTP_PASSWORD={password}"));
            env.push(format!("MAILER_FROM_ADDRESS={from}"));
        }
        env.extend(
            self.env
                .iter()
                .map(|(name, value)| format!("{name}={value}")),
        );
        env
    }

    /// Where Warder is opened, as BASE_URL says.
    pub fn origin(&self) -> String {
        let scheme = if self.disable_tls { "http" } else { "https" };
        format!("{scheme}://{HOST}")
    }
}

/// One container of the application.
pub struct App {
    pub container: String,
    /// Where its port 80 is published.
    pub url: String,
}

/// ONCE with one application, in a network of its own. Dropping it removes the containers, volumes and network.
pub struct Once {
    pub network: String,
    volume: String,
    apps: Vec<App>,
    /// Others in the network, such as a mail server.
    others: Vec<String>,
    volumes: Vec<String>,
}

impl Once {
    pub fn new() -> Self {
        static NUMBERS: AtomicUsize = AtomicUsize::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        let network = format!("warder-once-{}-{number}", std::process::id());
        docker(&["network", "create", &network]);
        let volume = docker(&["volume", "create"]);
        Self {
            network,
            volumes: vec![volume.clone()],
            volume,
            apps: Vec::new(),
            others: Vec::new(),
        }
    }

    /// Starts another container in the network, which is removed with the rest.
    pub fn add(&mut self, container: String) {
        self.others.push(container);
    }

    /// The container that runs now.
    pub fn app(&self) -> &App {
        self.apps.last().expect("deployed")
    }

    /// What ONCE does to install the application, to update it and to change its settings: it starts a new container
    /// on the volume beside the one that runs, waits until it answers `/up`, for at most 120 seconds, and then removes
    /// all others.
    pub async fn deploy(&mut self, settings: &Settings) -> &App {
        let mut arguments = vec![
            "run".to_owned(),
            "--detach".to_owned(),
            "--restart=always".to_owned(),
            format!("--network={}", self.network),
            format!("--mount=type=volume,source={},target=/storage", self.volume),
            format!(
                "--mount=type=volume,source={},target=/rails/storage",
                self.volume
            ),
            "--publish=127.0.0.1::80".to_owned(),
        ];
        arguments.extend(settings.env().into_iter().map(|it| format!("--env={it}")));
        arguments.push(image().to_owned());
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let container = docker(&arguments);
        let port = docker(&["port", &container, "80/tcp"]);
        let app = App {
            container,
            url: format!("http://{port}"),
        };
        let client = reqwest::Client::new();
        let healthy = async {
            loop {
                let answer = client.get(format!("{}/up", app.url)).send().await;
                if answer.is_ok_and(|it| it.status() == 200) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(120), healthy)
            .await
            .is_err()
        {
            let log = logs(&app.container);
            remove(&["rm", "--force", &app.container]);
            panic!("the new container did not answer /up within 120 seconds: {log}");
        }
        for old in self.apps.drain(..) {
            remove(&["rm", "--force", &old.container]);
        }
        self.apps.push(app);
        self.app()
    }

    /// What `once backup` does: it runs `/hooks/pre-backup` if the image has it, pauses the container unless that
    /// succeeded, and copies `/storage` out of it. Returns the copy, as a tar file in `into`.
    pub fn backup(&self, into: &Path) -> PathBuf {
        let container = &self.app().container;
        let hook = exec(container, &["test", "-e", "/hooks/pre-backup"]);
        let hooked = hook && exec(container, &["/hooks/pre-backup"]);
        if !hooked {
            docker(&["pause", container]);
        }
        let file = into.join("backup.tar");
        let copied = Command::new("docker")
            .args(["cp", &format!("{container}:/storage"), "-"])
            .stdout(fs::File::create(&file).unwrap())
            .stderr(Stdio::inherit())
            .status()
            .unwrap();
        if !hooked {
            docker(&["unpause", container]);
        }
        assert!(copied.success(), "the volume could not be copied");
        file
    }

    /// What `once remove --remove-data` does.
    pub fn remove_with_data(&mut self) {
        for app in self.apps.drain(..) {
            remove(&["rm", "--force", &app.container]);
        }
        remove(&["volume", "rm", &self.volume]);
    }

    /// What `once restore` does: it puts the backup into a new volume, runs `/hooks/post-restore` in a container of the
    /// image with that volume, ONCE's environment and `sleep infinity` in the place of the server, and then deploys
    /// the application on the volume. Its hook must succeed, and the restore fails otherwise.
    pub async fn restore(&mut self, backup: &Path, settings: &Settings) -> Result<&App, String> {
        self.volume = docker(&["volume", "create"]);
        self.volumes.push(self.volume.clone());
        // ONCE mounts the volume at /data and renames the entries from storage/ to data/, which comes to the same.
        let populating = docker(&[
            "create",
            &format!("--mount=type=volume,source={},target=/storage", self.volume),
            image(),
        ]);
        let copied = Command::new("docker")
            .args(["cp", "-", &format!("{populating}:/")])
            .stdin(fs::File::open(backup).unwrap())
            .stderr(Stdio::inherit())
            .status()
            .unwrap();
        remove(&["rm", "--force", &populating]);
        assert!(
            copied.success(),
            "the backup could not be put into the volume"
        );

        let mut arguments = vec![
            "run".to_owned(),
            "--detach".to_owned(),
            "--entrypoint=".to_owned(),
            format!("--mount=type=volume,source={},target=/storage", self.volume),
            format!(
                "--mount=type=volume,source={},target=/rails/storage",
                self.volume
            ),
        ];
        arguments.extend(settings.env().into_iter().map(|it| format!("--env={it}")));
        arguments.extend([
            image().to_owned(),
            "sleep".to_owned(),
            "infinity".to_owned(),
        ]);
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let hooking = docker(&arguments);
        let hooked = Command::new("docker")
            .args(["exec", &hooking, "/hooks/post-restore"])
            .output()
            .unwrap();
        remove(&["rm", "--force", &hooking]);
        if !hooked.status.success() {
            return Err(String::from_utf8_lossy(&hooked.stderr).into_owned());
        }
        Ok(self.deploy(settings).await)
    }

    /// What Warder changed in the container's own files, outside its volumes, as `docker diff` lists it: without what
    /// Docker changes in any container of the image, such as the places of the volumes.
    pub fn changed_outside_volumes(&self) -> Vec<String> {
        let volume = docker(&["volume", "create"]);
        let idle = docker(&[
            "run",
            "--detach",
            "--entrypoint=",
            &format!("--mount=type=volume,source={volume},target=/storage"),
            &format!("--mount=type=volume,source={volume},target=/rails/storage"),
            image(),
            "sleep",
            "infinity",
        ]);
        let by_docker = docker(&["diff", &idle]);
        remove(&["rm", "--force", &idle]);
        remove(&["volume", "rm", &volume]);
        let changed = docker(&["diff", &self.app().container]);
        let by_docker: Vec<&str> = by_docker.lines().collect();
        let changed = changed.lines().filter(|line| !by_docker.contains(line));
        changed.map(str::to_owned).collect()
    }

    /// Everything the container that runs now logged.
    pub fn log(&self) -> String {
        logs(&self.app().container)
    }
}

impl Drop for Once {
    fn drop(&mut self) {
        for container in self.apps.iter().map(|it| &it.container).chain(&self.others) {
            remove(&["rm", "--force", container]);
        }
        for volume in &self.volumes {
            remove(&["volume", "rm", "--force", volume]);
        }
        remove(&["network", "rm", &self.network]);
    }
}

/// Runs `command` in `container`, and returns whether it succeeded.
pub fn exec(container: &str, command: &[&str]) -> bool {
    let status = Command::new("docker")
        .args(["exec", container])
        .args(command)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    status.success()
}

fn logs(container: &str) -> String {
    let output = Command::new("docker")
        .args(["logs", container])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

/// Runs `docker`, and ignores whether what it removes is there.
fn remove(arguments: &[&str]) {
    let _ = Command::new("docker")
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
