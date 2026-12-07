# A deleted Project can be restored for seven days

Only an Owner deletes a Project. They type its name and re-enter their password, with a 2FA code if they use 2FA. The Project need not be archived first. Every Owner is emailed who deleted it and the last day to restore it; without SMTP, the Projects page is the only notice.

**Pending deletion.** For seven days the Project is pending deletion. Its pages are closed to everyone, and the Projects page lists it with the date it will be purged. Ingest, Notifications, Cron Monitors and work in progress behave as in an Archived Project (ADR 0012), and its DSN is kept.

**Restore.** An Owner may restore it during those days. It returns to the state it was in, active or archived, with the same DSN and everything it held, except data that expired meanwhile and the Notifications that were dropped. Its Cron Monitors wait for a first Check-in, as after unarchiving.

**Delete permanently now.** An Owner may end the seven days early, with the same confirmation as deleting. Someone who deletes a Project to free a full disk cannot wait a week.

**Purge.** A background job removes the Project's Log files and its payload directory (ADRs 0007 and 0009) without occupying the writer, then its database rows in small batches that give way to ingest. After a restart it carries on where it stopped. It removes everything the Project owns, including its keys, Channels, Alert rules, Cron Monitors and saved searches. One row stays, with the Project's id, when it was deleted and by whom, but not its name, so the id is never reused. From then on its DSN is treated as any unknown key.

## Considered Options

- **Purge at once**, as Sentry does. One mistaken confirmation would lose everything.
- **Revoke the DSN on deletion, and need a new one after a restore.** A restore exists to undo a mistake, and changing every application's configuration would defeat it. A leaked key is dealt with by rotating the DSN.
- **Make the seven days a setting.** One more thing to explain, when an Owner can already end them early.
- **Delete all the rows in one transaction.** It would hold the one writer, and ingest with it, for as long as a large Project takes.

## Consequences

- Deleting a Project frees no disk until it is purged.
- Backups made before the purge still hold the Project until they expire: 30 days for a standalone install (ADR 0003). The page that confirms deletion says so.
