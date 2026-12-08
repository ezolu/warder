# Logs are kept in one file per Project per day

Logs are stored in SQLite files apart from the main database, one per Project per UTC day: `logs/p<project>-d<day>.sqlite3`. Severity is a column. Expiring a day of Logs (ADR 0008) is deleting one file; removing a Project's Logs is deleting its files. Each file is written only through the one writer.

## Considered Options

- **One file per Project, per severity and per day.** It lets one severity be expired on its own by deleting files, but with seven severities it makes about seven times as many files, and an installation with many Projects ends up with hundreds of thousands. Expiring one severity early becomes a row delete instead.
- **All Logs in the main database.** Expiry becomes large deletes and vacuums, and Logs compete with Events and Issues for the same file.

## Consequences

- Search across days opens one file per day in range; the Logs explorer bounds its default range accordingly.
- What is in a day file, and how much space each Log takes, is in ADR 0020. How long a search may read is in ADR 0021.
