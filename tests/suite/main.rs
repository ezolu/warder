//! Warder's tests, in one test binary so that they link once.
//!
//! - `server`: the whole server over HTTP, started in this process with a clock the test moves.
//!   Nearly every test goes here.
//!   `signing_in` holds those about setup, sessions and what every page has in common, `inviting` those about Invitations and the list of Members, `managing` those about changing Roles, removing Members and leaving, `account` those about what a User changes about themselves, `two_factor` those about 2FA, `roles` the one that tries every address with every Role,
//!   `projects` those about Projects and their DSNs, `archiving` those about Archived Projects, `deleting` those about deleting and restoring a Project, `purging` those about the Purge that follows, `expiring` those about data that expires by age and the limits that protect the disk, `ingest` those about what SDKs may send and are answered,
//!   `refusals` those about Rate limits and what did not arrive, `room` those about how Projects share
//!   the room for it, `setting_aside` those about envelopes and disks that fail, `self_health` those about whether Warder itself is well, `issues` those about Events and what becomes of them, `events` those about the page of one Event,
//!   `finding` those about the lists of Issues and the search in them, `triaging` those about the preview and the breakdown of Tags, `resolving` those about what becomes of an Issue and its history, `muting` those about Mutes and how they end, `selecting` those about acting on many Issues at once, `labelling` those about Labels, `dashboard` those about the Dashboard, `cron_monitors` those about Check-ins and Cron Monitors, `cron_settings` those about what people do with a Cron Monitor on its page, `schedules` those about when the next run is expected, `judging` those about what becomes of each run, `failing` those about the Issues of Cron Monitors, `logs` those about Logs,
//!   `searching` those about the search for them, `counting` those about the counts beside them,
//!   `traces` those about Events and Logs of the same trace, `patterns` those about the Patterns view, `streaming` those about the Stream view, `saving` those about saved searches, and `captures` those that send again what real SDKs sent, `extending` those about an Extension that a binary built on the core passes, `adding` those about the tables, commands and jobs that it adds, `adding_pages` those about the pages that it adds, `signing_up` those about the Users, Organisations, Invitations and email that it works with, `filling_places` those about what it puts into the core's pages, `organisations` those about many Organisations, each in the address, and `apart` those that show that none of them can harm the others. `channels` holds those about Channels and where they may lead, with a network of their own, `alerting` those about Alert rules and the Notifications that they send, `chat` those about Slack, Mattermost, Discord, Telegram and Teams, `emails` those about email Channels, `confirming` those about other addresses that confirm where there are many Organisations, `waiting` those about Channels that fail and wait alone, and `smtp` those about the mail server that an Operator sets in Settings. `recovery` holds those about `warder recover`,
//!   which run the built binary against such a server. `resetting` holds those about email and the link to
//!   set a new password that Warder sends by it, with a mail server of their own.
//! - `certificates`: TLS that Warder serves itself. Most need a certificate authority in Docker, and run only
//!   when asked.
//! - `live`: real SDKs that send to the same server from Docker. They run only when asked.
//! - `browsers`: real browsers in Docker, which send a form on an Extension's page that leads to another site, go through
//!   a list of Issues with the keyboard shortcuts, and open every page on a phone and a computer, light and dark, with the
//!   keyboard and an accessibility check. They run only when asked.
//! - `budget`: the release build in a container with 1 CPU and 512 MB, under load. It runs only when asked.
//! - `process`: the built binary as a process, only for what cannot be seen from inside one:
//!   signals, commands and what an idle server does.
//! - `handing_over`: the same, as a server takes the data directory over from the one that runs on it, as ONCE
//!   has it do.
//! - `crashes`: the same, killed at many moments while SDKs send to it.
//! - `backups`: backups and restoring them, through the built binary, against servers in this process and processes.
//! - `installing`: the installer of a release, on a clean Linux server with systemd in Docker. Those run only when
//!   asked.
//! - `once`: the image for ONCE, against ONCE's contract, with what ONCE does in Docker. Those run only when asked.
//! - `updating`: the daily update and going back to the version before it, through the built binary and, when asked,
//!   on such a Linux server.

// Tests wait for real processes and sockets, so they may use real time.
#![allow(clippy::disallowed_methods)]

mod account;
mod adding;
mod adding_pages;
mod alerting;
mod apart;
mod archiving;
mod backups;
mod browsers;
mod budget;
mod captures;
mod certificates;
mod channels;
mod chat;
mod checking_in;
mod closing;
mod confirming;
mod counting;
mod crashes;
mod cron_monitors;
mod cron_settings;
mod dashboard;
mod deleting;
mod emailing;
mod emails;
mod events;
mod expiring;
mod extending;
mod failing;
mod filling_places;
mod finding;
mod handing_over;
mod ingest;
mod installing;
mod inviting;
mod issues;
mod judging;
mod labelling;
mod limiting;
mod live;
mod logs;
mod managing;
mod muting;
mod once;
mod organisations;
mod patterns;
mod process;
mod projects;
mod purging;
mod recovery;
mod refusals;
mod resetting;
mod resolving;
mod roles;
mod room;
mod saving;
mod schedules;
mod searching;
mod selecting;
mod self_health;
mod server;
mod setting_aside;
mod signing_in;
mod signing_up;
mod smtp;
mod streaming;
mod support;
mod timelines;
mod traces;
mod triaging;
mod two_factor;
mod updating;
mod waiting;
