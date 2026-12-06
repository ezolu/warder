# Event payloads are stored per Project

Each Event's payload is a gzip file under its Project's own directory in the data directory, `events/p<project>/…`. The database keeps the Event's row and the path to its file.

Removing a Project's payloads is removing one directory, and expiring Events reads only the Events being expired. Nothing ever needs to list every payload in the installation.

## Considered Options

- **One content-addressed store for the whole installation**, each file named by the hash of its bytes and shared by every Event with the same bytes. Each payload carries its own `event_id`, so two Events almost never share a file, and deciding whether a file is still used means scanning every Event, work that grows with everything kept.
- **Payloads as rows in SQLite.** Large blobs in the main database make backups, WAL growth and vacuum slower, for no gain over files.

## Consequences

- Identical payloads in different Projects are stored twice. In practice that is rare.
- Disk used per Project is the size of its directory, without a query.
- Project ids are never reused, so a new Project never finds an old one's files.
