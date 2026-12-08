//! Warder's tests, in one test binary so that they link once.
//!
//! - `server`: the whole server over HTTP, started in this process with a clock the test moves.
//!   Nearly every test goes here.
//! - `process`: the built binary as a process, only for what cannot be seen from inside one:
//!   signals, crashes, commands and what an idle server does.

// Tests wait for real processes and sockets, so they may use real time.
#![allow(clippy::disallowed_methods)]

mod process;
mod server;
mod support;
