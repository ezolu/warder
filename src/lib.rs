//! Warder's core. `warder`, the binary, is a thin shell on this library, and another binary can be
//! built on it in the same way.

mod backups;
pub mod cli;
mod client;
mod clock;
mod commands;
mod cron_monitors;
mod events;
pub mod extension;
mod health;
mod ingest;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no setting has a secret to encrypt yet")
)]
mod installation_key;
mod keeping;
mod links;
mod listening;
mod logs;
mod losses;
mod mailer;
mod notifications;
mod outbound;
mod pages;
mod people;
mod processing;
mod projects;
mod room;
mod server;
pub mod storage;
#[cfg(feature = "testing")]
pub mod testing;
mod tls;
mod usage;

pub use backups::Settings as BackupSettings;
pub use client::{InvalidTrustedProxies, TrustedProxies};
pub use clock::{Clock, ManualClock};
pub use installation_key::{InstallationKey, InvalidInstallationKey};
pub use keeping::{Disk, SystemDisk};
pub use links::{BaseUrl, InvalidBaseUrl};
pub use mailer::{InvalidSmtp, Smtp};
pub use outbound::{ChannelHosts, InvalidChannelHosts, Network, Outbound};
pub use people::{InvalidSetupCode, SetupCode};
pub use server::{Config, Server, StartError};
pub use tls::{AcmeDirectory, InvalidDirectory, Tls};
pub use usage::Usage;
