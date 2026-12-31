//! The one-command install: a release, built as releases are, installed on a clean Linux server with systemd from
//! files in place of GitHub Releases.
//!
//! All but the first need Docker, so they run only when asked: `cargo test --locked installing:: -- --ignored`.

use std::{fs, path::Path, process::Command};

use crate::support::linux::{HOST, LinuxServer, RELEASES, arch, release};

#[test]
fn the_installer_takes_every_setting_and_the_guide_explains_each() {
    let help = Command::new(env!("CARGO_BIN_EXE_warder"))
        .arg("--help")
        .env_clear()
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let mut settings: Vec<&str> = help
        .split("[env: ")
        .skip(1)
        .map(|rest| rest.split(['=', ']']).next().unwrap())
        .collect();
    // Those for email are only in the environment, and listed at the end.
    let email = help.split_once("Settings for email").unwrap().1;
    let email = email.lines().filter_map(|line| {
        let name = line.strip_prefix("  ")?.split_whitespace().next()?;
        name.chars()
            .all(|it| it.is_ascii_uppercase() || it == '_')
            .then_some(name)
    });
    settings.extend(email);
    assert!(settings.len() > 10, "{help}");

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let installer = fs::read_to_string(root.join("install.sh")).unwrap();
    let taken = installer.split_once("SETTINGS=\"").unwrap().1;
    let taken: Vec<&str> = taken
        .split('"')
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    let guide = fs::read_to_string(root.join("docs/self-hosting/README.md")).unwrap();
    for setting in &settings {
        // The data directory is the service's own.
        if *setting != "DATA_DIR" {
            assert!(
                taken.contains(setting),
                "the installer does not take {setting}"
            );
        }
        assert!(
            guide.contains(&format!("| `{setting}` |")),
            "the guide does not explain {setting}"
        );
    }
    for setting in taken {
        assert!(settings.contains(&setting), "{setting} is no setting");
    }
}

/// What a release names of the code of others in its binary: each crate, with the licence that the crate itself declares
/// and the texts of it.
#[test]
#[ignore = "needs Docker"]
fn the_notices_of_a_release_name_every_crate_in_its_binary_with_its_licence() {
    let release = release();
    let notices = fs::read_to_string(release.join("THIRD-PARTY-NOTICES.txt")).unwrap();
    let binary = fs::read(release.join(format!("warder-linux-{}", arch()))).unwrap();
    let crates = crates_named_in(&binary);
    // Most crates keep the paths of their source in the binary, for the places of panics.
    assert!(crates.len() > 50, "{crates:?}");
    let metadata = Command::new(env!("CARGO"))
        .args(["metadata", "--locked", "--format-version", "1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(metadata.status.success());
    let metadata: serde_json::Value = serde_json::from_slice(&metadata.stdout).unwrap();
    let packages = metadata["packages"].as_array().unwrap();
    for (name, version) in &crates {
        let package = packages
            .iter()
            .find(|it| it["name"] == name.as_str() && it["version"] == version.as_str());
        let licence = package.and_then(|it| it["license"].as_str());
        let licence = licence.unwrap_or_else(|| panic!("{name} {version} declares no licence"));
        let row = format!("{name} {version}: {licence}");
        let row = notices.lines().find(|line| {
            line.starts_with(&format!("{row}."))
                || line.starts_with(&format!("{row}, taken under MIT."))
        });
        let row = row.unwrap_or_else(|| panic!("{name} {version} under {licence} is not listed"));
        let texts = row
            .split(". Text ")
            .nth(1)
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        for text in texts.split(", ") {
            let heading = format!("\nText {text}, for ");
            let (_, rest) = notices
                .split_once(&heading)
                .unwrap_or_else(|| panic!("{row}"));
            let names = rest.lines().next().unwrap();
            let named = names
                .split(", ")
                .any(|it| it == format!("{name} {version}"));
            assert!(named, "Text {text} is not for {name} {version}: {names}");
        }
    }
}

/// The crates, by name and version, whose source the binary has paths of, as Cargo's registry lays them out.
fn crates_named_in(binary: &[u8]) -> std::collections::BTreeSet<(String, String)> {
    const REGISTRY: &[u8] = b"/registry/src/";
    let mut crates = std::collections::BTreeSet::new();
    for (at, _) in binary
        .windows(REGISTRY.len())
        .enumerate()
        .filter(|(_, it)| *it == REGISTRY)
    {
        let path = &binary[at + REGISTRY.len()..];
        let mut parts = path.split(|it| *it == b'/');
        let (Some(_index), Some(directory)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Ok(directory) = std::str::from_utf8(directory) else {
            continue;
        };
        let split = directory.char_indices().find(|(at, it)| {
            *it == '-' && directory[at + 1..].starts_with(|it: char| it.is_ascii_digit())
        });
        if let Some((split, _)) = split {
            let (name, version) = (&directory[..split], &directory[split + 1..]);
            crates.insert((name.to_owned(), version.to_owned()));
        }
    }
    crates
}

#[test]
#[ignore = "needs Docker"]
fn one_command_installs_a_locked_down_service_that_serves_tls_and_running_it_again_does_no_harm() {
    let server = LinuxServer::start();
    // As the Operator does it, who is not root.
    let installed = server.install_with_tls();
    let said = installed.stdout;
    assert!(
        said.contains(&format!("Open https://{HOST}/setup and enter")),
        "{said}"
    );

    // Only the Operator is shown the code that the first page asks for, so nobody else can take the new server.
    let code = server.operator("sudo warder setup-code").stdout;
    let code = code.lines().last().unwrap();
    assert!(said.lines().any(|line| line == code), "{said}");

    // With the system's certificate authorities, it got a certificate, which it serves on port 443, and it sends
    // plain requests on port 80 there.
    let certificate = server.certificate();
    let plain =
        format!("curl -sS -o /dev/null -w '%{{http_code}} %{{redirect_url}}' http://{HOST}/up");
    let plain = server.must(&plain);
    assert_eq!(plain, format!("308 https://{HOST}/up"));

    // It runs as a user of its own, with its data in a directory that only that user can open, in a sandbox.
    let pid = server.main_pid();
    let user = server.must(&format!("stat --format %U /proc/{pid}"));
    assert_eq!(user.trim(), "warder");
    let data = server.must("stat --format '%U %a' /var/lib/warder");
    assert_eq!(data.trim(), "warder 700");
    let security = server.must("systemd-analyze security --no-pager warder.service");
    let exposure = security
        .split("Overall exposure level for warder.service: ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|level| level.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("{security}"));
    assert!(exposure <= 2.0, "{security}");

    // The command reaches the service through the socket in its data directory, which is why it can tell this:
    // the command by itself would find the data directory in use.
    let recover = server.operator("sudo warder recover nobody@example.com");
    assert!(!recover.succeeded);
    assert_eq!(
        recover.stderr.trim(),
        "error: no User has the email address nobody@example.com"
    );
    let backup = server.operator("sudo warder backup");
    assert!(backup.succeeded, "{}", backup.stderr);
    assert!(
        backup.stdout.contains("to /var/lib/warder/backups/"),
        "{}",
        backup.stdout
    );

    // And it restores that backup once the service is stopped, as the user of the service.
    let taken = backup
        .stdout
        .split("to ")
        .last()
        .unwrap()
        .trim_end_matches(".\n");
    let refused = server.operator(&format!("sudo warder restore {taken}"));
    assert!(!refused.succeeded, "{}", refused.stdout);
    let restored = server.operator(&format!(
        "sudo systemctl stop warder && sudo warder restore {taken} && sudo systemctl start warder"
    ));
    assert!(restored.succeeded, "{}", restored.stderr);
    assert!(
        restored.stdout.starts_with("Restored the backup taken"),
        "{}",
        restored.stdout
    );
    server.must("test -z \"$(find /var/lib/warder ! -user warder)\"");
    assert_eq!(server.certificate(), certificate);
    let pid = server.main_pid();

    // Again, also with other settings, which it leaves as they were.
    let settings = server.must("cat /etc/warder/warder.env");
    let again = server.install("BASE_URL=https://elsewhere.example.com");
    assert!(again.succeeded, "{}", again.stderr);
    assert!(
        again
            .stdout
            .contains("kept the settings in /etc/warder/warder.env"),
        "{}",
        again.stdout
    );
    assert!(
        again.stdout.contains("installed and running already"),
        "{}",
        again.stdout
    );
    // Nobody has set it up yet, so it shows the code again.
    let code = server.operator("sudo warder setup-code").stdout;
    assert!(again.stdout.contains(&code), "{}", again.stdout);
    assert_eq!(server.main_pid(), pid);
    assert_eq!(server.must("cat /etc/warder/warder.env"), settings);
    assert_eq!(server.certificate(), certificate);
    assert!(server.must("ls /var/lib/warder/backups").contains('Z'));
}

#[test]
#[ignore = "needs Docker"]
fn the_installer_makes_an_installation_key_only_where_the_operator_has_set_none() {
    let server = LinuxServer::start();
    server.install_with_tls();
    let made = server.key();
    assert!(made.len() >= 32, "{made}");

    // One that a drop-in sets, in either way, and that the service has not read yet.
    let before = server.without_key();
    let theirs = "o".repeat(40);
    server.must("mkdir -p /etc/systemd/system/warder.service.d");
    for drop_in in [
        format!("Environment=SECRET_KEY_BASE={theirs}"),
        "EnvironmentFile=/etc/warder-key".to_owned(),
    ] {
        server.must(&format!(
            "printf 'SECRET_KEY_BASE={theirs}' > /etc/warder-key; \
            printf '[Service]\\n%s\\n' \"{drop_in}\" > /etc/systemd/system/warder.service.d/key.conf"
        ));
        let again = server.install("");
        assert!(again.succeeded, "{}", again.stderr);
        assert_eq!(server.must("cat /etc/warder/warder.env"), before);
        server.must("systemctl daemon-reload && systemctl restart warder.service");
        assert_eq!(server.key(), theirs);
        server.must(
            "rm /etc/systemd/system/warder.service.d/key.conf /etc/warder-key \
            && systemctl daemon-reload && systemctl reset-failed warder.service \
            && systemctl restart warder.service",
        );
        assert_eq!(server.key(), "");
    }

    // systemd takes a quote that is never closed up to the end of the file, so a key there would change that value.
    server
        .must("cd /etc/warder && cp -a warder.env kept && printf '\\nTHEIRS=\"open' >> warder.env");
    let open = server.must("cat /etc/warder/warder.env");
    let left = server.install("");
    assert!(left.succeeded, "{}", left.stderr);
    assert_eq!(server.must("cat /etc/warder/warder.env"), open);
    assert!(left.stdout.contains("a quote that is never closed"));
    server.must("cd /etc/warder && mv kept warder.env");

    // Without any, it takes the one given, unless Warder would refuse that.
    let refused = server.install("SECRET_KEY_BASE=short");
    assert!(!refused.succeeded);
    assert_eq!(server.must("cat /etc/warder/warder.env"), before);
    let given = "g".repeat(32) + "$1";
    let taken = server.install(&format!("SECRET_KEY_BASE='{given}'"));
    assert!(taken.succeeded, "{}", taken.stderr);
    assert_eq!(server.key(), given);
    let kept = server.install(&format!("SECRET_KEY_BASE={theirs}"));
    assert!(kept.succeeded, "{}", kept.stderr);
    assert_eq!(server.key(), given);
}

#[test]
#[ignore = "needs Docker"]
fn a_release_is_installed_only_if_it_has_its_checksum_and_then_replaces_the_one_that_runs() {
    let server = LinuxServer::start();
    server.install_with_tls();
    let (pid, certificate) = (server.main_pid(), server.certificate());
    let installed = server.must("sha256sum /usr/local/lib/warder/warder");

    // A binary that is not the one that SHA256SUMS names, as if it was damaged on the way.
    let binary = format!("warder-linux-{}", arch());
    let other = tempfile::tempdir().unwrap();
    for file in fs::read_dir(release()).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), other.path().join(file.file_name())).unwrap();
    }
    let mut changed = fs::read(other.path().join(&binary)).unwrap();
    // Nothing reads past the end of the program, so it still runs.
    changed.push(0);
    fs::write(other.path().join(&binary), &changed).unwrap();
    server.put_release(other.path(), "download/v0.0.1");
    let refused = server.install("WARDER_VERSION=v0.0.1");
    assert!(!refused.succeeded);
    assert_eq!(
        refused.stderr.trim(),
        format!(
            "warder: {binary} does not have the checksum in SHA256SUMS, so nothing was changed"
        )
    );
    assert_eq!(
        server.must("sha256sum /usr/local/lib/warder/warder"),
        installed
    );
    assert_eq!(server.main_pid(), pid);

    // Once it is the one named there, it takes the place of the other, on the same data.
    server.must(&format!(
        "cd /srv/releases/download/v0.0.1 && grep -v ' {binary}$' SHA256SUMS > sums \
        && sha256sum {binary} >> sums && mv sums SHA256SUMS"
    ));
    // As an update is, after a backup.
    let replaced = server.install("WARDER_VERSION=v0.0.1 WARDER_WATCH=1");
    assert!(replaced.succeeded, "{}", replaced.stderr);
    assert!(
        replaced
            .stdout
            .contains("runs, and is kept. The backup taken before it is"),
        "{}",
        replaced.stdout
    );
    assert_ne!(
        server.must("sha256sum /usr/local/lib/warder/warder"),
        installed
    );
    assert_ne!(server.main_pid(), pid);
    assert_eq!(server.certificate(), certificate);
}

/// The latest release on GitHub is never a pre-release, which the release workflow marks as one. Nor can one be asked for,
/// as the daily update would then go to the latest, which is older.
#[test]
#[ignore = "needs Docker"]
fn a_pre_release_is_never_installed() {
    let server = LinuxServer::start();
    for version in ["v9.0.0-rc.1", "v9.0.0+build", "v9.0", "9.0.0"] {
        let refused = server.install(&format!("BASE_URL=https://{HOST} WARDER_VERSION={version}"));
        assert!(!refused.succeeded, "{version}");
        assert_eq!(
            refused.stderr.trim(),
            "warder: WARDER_VERSION is latest or a version such as v1.2.0",
            "{version}"
        );
    }
    server.must("! test -e /usr/local/lib/warder");
}

#[test]
#[ignore = "needs Docker"]
fn uninstalling_keeps_the_data_and_the_settings_unless_the_operator_asks_to_remove_them() {
    let server = LinuxServer::start();
    server.install_with_tls();
    let certificate = server.certificate();

    let uninstalled = server.operator("sh /usr/local/lib/warder/install.sh --uninstall");
    assert!(uninstalled.succeeded, "{}", uninstalled.stderr);
    let gone = server.root("systemctl cat warder.service");
    assert!(!gone.succeeded);
    let left = server.must("ls /usr/local/bin/warder /usr/local/lib/warder 2>&1 || true");
    assert!(!left.contains("/usr/local/lib/warder:"), "{left}");
    assert!(left.matches("No such file").count() == 2, "{left}");
    server.must("test -s /var/lib/warder/warder.sqlite3 && test -s /etc/warder/warder.env");

    // Installed again without any settings, it goes on with the same data: it has its certificate already.
    let again = server.install("");
    assert!(again.succeeded, "{}\n{}", again.stderr, server.log());
    assert_eq!(server.certificate(), certificate);

    let removed = server.operator("sh /usr/local/lib/warder/install.sh --uninstall --remove-data");
    assert!(removed.succeeded, "{}", removed.stderr);
    for path in ["/var/lib/warder", "/etc/warder", "/usr/local/lib/warder"] {
        server.must(&format!("! test -e {path}"));
    }
    server.must("! getent passwd warder");
    // Now it is the first time again.
    let first = server.install("");
    assert!(!first.succeeded);
    assert!(
        first
            .stderr
            .contains("set BASE_URL to the address people will open"),
        "{}",
        first.stderr
    );
    assert!(first.stderr.contains(RELEASES), "{}", first.stderr);
}
