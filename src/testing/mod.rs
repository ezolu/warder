//! What tests need to run the real server, for the core's own tests and for those of a binary built on it, with an
//! Extension of its own. It is built only with the feature `testing`, so a normal build has none of it.
//!
//! - [`server::TestServer`] starts the server in the test's process, over real HTTP, on a temporary data directory, with
//!   a [`crate::ManualClock`] that the test moves, in a network of its own that reaches nothing, and with any
//!   [`crate::extension::Extension`].
//! - [`browser::Browser`] opens its pages and sends forms, without JavaScript.
//! - [`mail::MailServer`] is a mail server that keeps what it is sent.
//! - [`sdk::Sdk`] sends what a Sentry SDK sends.
//! - [`internet::Internet`] is a network made up for one test, with receivers in it.
//! - [`process::Executable`] runs a built binary as a process, such as `warder` or one built on the core.
//!
//! It may change in any release, as the Extension may.

pub mod browser;
pub mod internet;
pub mod mail;
pub mod process;
pub mod sdk;
pub mod server;

use std::time::Duration;

/// The setup code of every server that a test starts here, which first-run setup asks for.
pub const SETUP_CODE: &str = "setup-code-of-the-tests";

/// How long a test waits for something that should happen at once, before it fails.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// Waits for something that should happen at once, and fails the test if it does not.
#[expect(
    clippy::disallowed_methods,
    reason = "a test waits in real time for what happens at once"
)]
pub async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .expect("did not happen in time")
}
