//! A clean Linux server with systemd in Docker, a release of Warder that it installs from files in place of GitHub
//! Releases, and a certificate authority that it reaches.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde_json::json;

use super::container::docker;

/// Pebble, which Let's Encrypt makes for tests like these.
const PEBBLE: &str = "ghcr.io/letsencrypt/pebble:2.10.1\
    @sha256:ddf230642b1a584f519f32e347de1b05a6e4c1f6c35c1863b33effeab5f78199";

/// The name of the server, which people open.
pub const HOST: &str = "warder.example.com";
/// Where the releases are on the server, in GitHub's layout.
pub const RELEASES: &str = "file:///srv/releases";
/// The directory of the certificate authority there.
pub const DIRECTORY: &str = "https://pebble:14000/dir";

/// The files of a release for the processor of Docker's machine, built as a release is, once for all tests. Set
/// `WARDER_RELEASE` to a directory with those of `scripts/assemble-release`, to test them instead.
pub fn release() -> &'static Path {
    static RELEASE: OnceLock<PathBuf> = OnceLock::new();
    RELEASE.get_or_init(|| {
        if let Some(directory) = env::var_os("WARDER_RELEASE") {
            return fs::canonicalize(directory).expect("WARDER_RELEASE is a directory");
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("release");
        let _ = fs::remove_dir_all(&directory);
        run(Command::new(root.join("scripts/build-release"))
            .arg(&directory)
            .arg(arch()));
        run(Command::new(root.join("scripts/assemble-release")).arg(&directory));
        directory
    })
}

/// The processor of Docker's machine, as releases name it.
pub fn arch() -> &'static str {
    match docker(&["info", "--format", "{{.Architecture}}"]).as_str() {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        other => panic!("there is no release for {other}"),
    }
}

#[track_caller]
fn run(command: &mut Command) {
    let status = command.stderr(Stdio::inherit()).status().unwrap();
    assert!(status.success(), "{command:?}");
}

/// What a command printed, and whether it succeeded.
pub struct Ran {
    pub succeeded: bool,
    pub stdout: String,
    pub stderr: String,
}

impl From<Output> for Ran {
    fn from(output: Output) -> Self {
        Self {
            succeeded: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

/// The server, called [`HOST`], and the authority, called pebble, in a network of their own. The release is in
/// [`RELEASES`] as the latest, and the server trusts the authority. Dropping it removes all of them.
pub struct LinuxServer {
    network: String,
    pebble: String,
    server: String,
}

impl LinuxServer {
    pub fn start() -> Self {
        let release = release();
        let image = build_image();
        // Tests run side by side, each in a network of its own, which reaches nothing else.
        static NETWORKS: AtomicUsize = AtomicUsize::new(0);
        let number = NETWORKS.fetch_add(1, Ordering::Relaxed);
        let network = format!("warder-installing-{}-{number}", std::process::id());
        docker(&["network", "create", "--internal", &network]);
        let mut started = Self {
            network,
            pebble: String::new(),
            server: String::new(),
        };
        started.pebble = start_pebble(&started.network);
        started.server = docker(&[
            "run",
            "--detach",
            // systemd needs it to run in a container, and the service's sandbox too.
            "--privileged",
            "--cgroupns=private",
            "--tmpfs=/run",
            "--tmpfs=/run/lock",
            // As on many a server, nothing in /tmp may be run.
            "--tmpfs=/tmp:rw,noexec,nosuid,nodev",
            &format!("--network={}", started.network),
            &format!("--network-alias={HOST}"),
            &format!("--hostname={HOST}"),
            &image,
        ]);
        started.until_booted();
        started.put_release(release, "latest/download");

        let trusted = tempfile::NamedTempFile::new().unwrap();
        let pebble = format!("{}:/files/certificate", started.pebble);
        docker(&["cp", &pebble, trusted.path().to_str().unwrap()]);
        let into = format!(
            "{}:/usr/local/share/ca-certificates/pebble.crt",
            started.server
        );
        docker(&["cp", trusted.path().to_str().unwrap(), &into]);
        started.must("update-ca-certificates");
        started
    }

    /// Waits until it has booted, even if some unit failed, as one that loads modules of the kernel does in a
    /// container. Until systemd answers at all, it is offline, which can be the case just after the container started.
    fn until_booted(&self) {
        let booted = self.root(
            "timeout 60 sh -c 'until state=$(systemctl is-system-running --wait); \
            [ \"$state\" = running ] || [ \"$state\" = degraded ]; do sleep 0.1; done'; \
            systemctl is-system-running",
        );
        assert!(
            ["running", "degraded"].contains(&booted.stdout.trim()),
            "{}\n{}\n{}",
            booted.stdout,
            booted.stderr,
            self.root("systemctl list-units --no-pager --all; journalctl --no-pager -b")
                .stdout
                + &docker(&["inspect", "--format", "{{json .State}}", &self.server])
        );
    }

    /// Cuts the server off from power, as all its processes are killed at once, and starts it again once it is off.
    /// Its disk keeps what was written to it.
    pub fn cut_power(&self) {
        docker(&["kill", "--signal=KILL", &self.server]);
        docker(&["wait", &self.server]);
        docker(&["start", &self.server]);
        self.until_booted();
    }

    /// Puts the files in `directory` where the installer finds those of a release, at `path` in [`RELEASES`].
    pub fn put_release(&self, directory: &Path, path: &str) {
        self.must(&format!("mkdir -p /srv/releases/{path}"));
        let from = format!("{}/.", directory.display());
        let to = format!("{}:/srv/releases/{path}", self.server);
        docker(&["cp", &from, &to]);
    }

    /// Runs `script` as root, with `sh`.
    pub fn root(&self, script: &str) -> Ran {
        self.exec(&["exec", &self.server, "sh", "-c", script])
    }

    /// Runs `script` as the Operator, who is no root but may use sudo.
    pub fn operator(&self, script: &str) -> Ran {
        let arguments = ["exec", "--user=ops", "--workdir=/home/ops"];
        let mut arguments = arguments.to_vec();
        arguments.extend([self.server.as_str(), "sh", "-c", script]);
        self.exec(&arguments)
    }

    /// Runs `script` as root, and returns what it printed. It fails the test if the script fails.
    #[track_caller]
    pub fn must(&self, script: &str) -> String {
        let ran = self.root(script);
        assert!(ran.succeeded, "{script}\n{}\n{}", ran.stdout, ran.stderr);
        ran.stdout
    }

    fn exec(&self, arguments: &[&str]) -> Ran {
        Command::new("docker")
            .args(arguments)
            .output()
            .unwrap()
            .into()
    }

    /// Runs the installer of the release as the Operator does, with `settings` before `sh`, such as
    /// `BASE_URL=https://warder.example.com`.
    pub fn install(&self, settings: &str) -> Ran {
        self.operator(&format!(
            "curl -fsSL {RELEASES}/latest/download/install.sh \
            | WARDER_RELEASES={RELEASES} {settings} sh"
        ))
    }

    /// Installs it as the service that serves TLS, with a certificate from the authority, and waits until it does.
    #[track_caller]
    pub fn install_with_tls(&self) -> Ran {
        let installed = self.install(&format!(
            "BASE_URL=https://{HOST} ACME_DIRECTORY={DIRECTORY}"
        ));
        assert!(
            installed.succeeded,
            "{}\n{}",
            installed.stdout, installed.stderr
        );
        self.certificate();
        installed
    }

    /// The fingerprint of the certificate that Warder serves, once it serves one that the authority issued.
    #[track_caller]
    pub fn certificate(&self) -> String {
        // What the authority signs certificates with.
        self.must(
            "test -e /root/issued.pem || curl -fsS https://pebble:15000/roots/0 -o /root/issued.pem",
        );
        let up = format!("curl -fsS --cacert /root/issued.pem https://{HOST}/up -o /dev/null");
        self.must(&format!(
            "timeout 60 sh -c 'until {up} 2>/dev/null; do sleep 0.1; done'"
        ));
        let shown = self.must(&format!(
            "openssl s_client -connect {HOST}:443 -servername {HOST} </dev/null 2>/dev/null \
            | openssl x509 -noout -fingerprint -sha256"
        ));
        shown.trim().to_owned()
    }

    /// The process of the service, or 0 if it does not run.
    pub fn main_pid(&self) -> String {
        let pid = self.must("systemctl show --property MainPID --value warder.service");
        pid.trim().to_owned()
    }

    /// Leaves the settings without an Installation key, as releases wrote them before there was one, and as an Operator
    /// may have changed them: with rights of their own and no end to the last line. Returns the file.
    pub fn without_key(&self) -> String {
        self.must(
            "cd /etc/warder && grep -v SECRET_KEY_BASE warder.env > kept \
            && printf '# SECRET_KEY_BASE=none' >> kept \
            && mv kept warder.env && chown root:ops warder.env && chmod 640 warder.env \
            && systemctl restart warder.service && cat warder.env",
        )
    }

    /// The Installation key that the running service has, or nothing.
    pub fn key(&self) -> String {
        let pid = self.main_pid();
        let of_service = format!("tr '\\0' '\\n' < /proc/{pid}/environ");
        let key = self.must(&format!("{of_service} | sed -n 's/^SECRET_KEY_BASE=//p'"));
        key.trim().to_owned()
    }

    /// Everything that the service logged.
    pub fn log(&self) -> String {
        self.root("journalctl --no-pager --output cat --unit warder.service")
            .stdout
    }
}

impl Drop for LinuxServer {
    fn drop(&mut self) {
        let remove = |arguments: &[&str]| {
            let _ = Command::new("docker").args(arguments).output();
        };
        for container in [&self.server, &self.pebble] {
            if !container.is_empty() {
                remove(&["rm", "--force", "--volumes", container]);
            }
        }
        remove(&["network", "rm", &self.network]);
    }
}

/// Builds `tests/install/Dockerfile`, and keeps it for the next test.
fn build_image() -> String {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/install");
    let image = "warder-install-server";
    docker(&[
        "build",
        "--quiet",
        "--tag",
        image,
        directory.to_str().unwrap(),
    ]);
    image.to_owned()
}

/// Starts the authority, which serves with a certificate of its own for the name pebble, and checks hosts on
/// ports 80 and 443 as a real one does.
fn start_pebble(network: &str) -> String {
    let made = rcgen::generate_simple_self_signed(["pebble".to_owned()]).unwrap();
    let files = tempfile::tempdir().unwrap();
    let config = json!({ "pebble": {
        "listenAddress": "0.0.0.0:14000",
        "managementListenAddress": "0.0.0.0:15000",
        "certificate": "/files/certificate",
        "privateKey": "/files/private",
        "httpPort": 80,
        "tlsPort": 443,
    }});
    fs::write(files.path().join("config.json"), config.to_string()).unwrap();
    fs::write(files.path().join("certificate"), made.cert.pem()).unwrap();
    fs::write(
        files.path().join("private"),
        made.signing_key.serialize_pem(),
    )
    .unwrap();
    let container = docker(&[
        "create",
        &format!("--network={network}"),
        "--network-alias=pebble",
        "--env=PEBBLE_VA_NOSLEEP=1",
        // It would refuse some requests at random, and check the host for only half the orders.
        "--env=PEBBLE_WFE_NONCEREJECT=0",
        "--env=PEBBLE_AUTHZREUSE=0",
        PEBBLE,
        "-config=/files/config.json",
        "-strict",
    ]);
    let from = format!("{}/.", files.path().display());
    docker(&["cp", &from, &format!("{container}:/files")]);
    docker(&["start", &container]);
    container
}
