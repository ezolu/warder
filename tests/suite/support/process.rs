//! Runs the built `warder` as a process.

use std::{path::Path, process::Output, sync::LazyLock};

pub use warder::testing::process::{Executable, Exited, WarderProcess};

/// The built `warder`.
pub static WARDER: LazyLock<Executable> =
    LazyLock::new(|| Executable::new(env!("CARGO_BIN_EXE_warder")));

/// Runs `warder` with `arguments` as a command on `data_dir`, and waits for it to exit.
pub async fn command(data_dir: &Path, arguments: &[&str], settings: &[(&str, &str)]) -> Output {
    WARDER.command(data_dir, arguments, settings).await
}

pub async fn recover(data_dir: &Path, email: &str) -> Output {
    command(data_dir, &["recover", email], &[]).await
}

/// The link that `warder recover` prints.
pub async fn recovery_link(data_dir: &Path, email: &str) -> String {
    link_in(&recover(data_dir, email).await)
}

/// The link in the last line of what a command printed.
#[track_caller]
pub fn link_in(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    let printed = str::from_utf8(&output.stdout).unwrap();
    let link = printed.lines().last().unwrap();
    assert!(link.starts_with("http"), "{printed}");
    link.to_owned()
}
