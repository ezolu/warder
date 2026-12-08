//! Warder's tests, in one test binary so that they link once.
//!
//! - `server`: the whole server over HTTP, started in this process with a clock the test moves.
//!   Nearly every test goes here.
//!   `signing_in` holds those about setup, sessions and what every page has in common, `projects`
//!   those about Projects and their DSNs, `ingest` those about what SDKs may send and are answered,
//!   `refusals` those about Rate limits and what did not arrive, `room` those about how Projects share
//!   the room for it, and `issues` those about Events and what becomes of them.
//! - `process`: the built binary as a process, only for what cannot be seen from inside one:
//!   signals, crashes, commands and what an idle server does.

// Tests wait for real processes and sockets, so they may use real time.
#![allow(clippy::disallowed_methods)]

mod ingest;
mod issues;
mod process;
mod projects;
mod refusals;
mod room;
mod server;
mod signing_in;
mod support;
