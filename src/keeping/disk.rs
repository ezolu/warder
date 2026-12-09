//! How much room is left on the disk of the data directory, for the free-space floor (ADR 0008).

use std::{io, path::Path};

/// Says how much room is left on a disk. Warder asks the system; a test can stand in for it.
pub trait Disk: Send + Sync {
    /// How many bytes Warder may still write to the disk that holds `path`.
    fn available(&self, path: &Path) -> io::Result<u64>;
}

/// The system's disks.
pub struct SystemDisk;

impl Disk for SystemDisk {
    fn available(&self, path: &Path) -> io::Result<u64> {
        let found = rustix::fs::statvfs(path)?;
        // Those that only the superuser may use are left out.
        Ok(found.f_bavail.saturating_mul(found.f_frsize))
    }
}
