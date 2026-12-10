//! Warder built on the core with the small Extension of the tests, as another binary would be (ADR 0017). The test of
//! the budget runs it, to show that an Extension fits the same budget as Warder itself:
//!
//! ```sh
//! cargo build --release --example test_extension    # target/release/examples/test_extension
//! ```
//!
//! The `Dockerfile` builds it as a static binary, as releases are, in the stage `extension`.

use std::process::ExitCode;

#[path = "../tests/suite/support/extension.rs"]
#[allow(dead_code)]
mod extension;

fn main() -> ExitCode {
    warder::cli::run_with(extension::TestExtension::new())
}
