# The Operator runs the installation, and an Organisation can be closed

Running the server and running the Organisation are different jobs, even when one person does both. Keeping them apart lets a binary that holds many Organisations (ADR 0017) keep one Organisation's Owners away from figures about the others.

**Operator.** An **Operator** runs the installation. Self-health, the limits that protect the server, the default Retention periods, SMTP and backups are theirs. In Warder's own binary every Owner is an Operator, so nothing changes for a self-hoster. An Extension can answer otherwise. With many Organisations, self-health shows Projects by id, not by name, and the Operator's pages are in an area of their own (ADR 0019).

A Project's Rate limit is a setting of the Project, not of the installation: Owners and Admins set it.

**Turning off the Log disk cap.** An Operator may turn off the Log disk cap (ADR 0008). It removes the oldest days of Logs in the whole installation, so with many Organisations one could cost another its Logs. The free-space floor still protects the disk.

**Closed Organisation.** An Extension can close an Organisation and open it again, through a function of the core. Nothing in Warder's own binary does. While it is closed:

- all its ingest is refused as for an Archived Project (ADR 0012), Check-ins included, with scope `organization` and reason `organization_closed`;
- no Notifications, Invitations or confirmation requests (ADR 0023) are sent, and queued Notifications are dropped;
- its pages are shut to every Member, who see only that it is closed, with the Extension's own text if it gives one (ADR 0019);
- its Cron Monitors stop expecting runs;
- its data is kept, and expires by age.

Once it is open again, the same DSNs work within the hour, and each Cron Monitor waits for its first Check-in.

## Considered Options

- **Let Owners be the Operators everywhere.** With many Organisations, each would see the others' figures and could change the server's limits.
- **Ask the Extension at each place a closed Organisation matters.** Ingest, Notifications, Invitations, pages and Cron Monitors would each need a seam, and a forgotten one would stay open.
- **Archive every Project instead.** The pages would stay open, and opening the Organisation again could not tell which Projects were already archived.

## Consequences

- With the Log disk cap off, only age removes Logs. If the disk fills to the free-space floor, Events and Logs are refused for everyone, so the Operator must watch the disk.
