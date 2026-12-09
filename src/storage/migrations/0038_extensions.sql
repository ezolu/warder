-- The migrations of an Extension's tables (ADR 0017) that have run, by the prefix of its tables, in their order. They are
-- apart from the core's, which run first.
CREATE TABLE extension_migrations (
    prefix TEXT NOT NULL,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (prefix, position)
) STRICT, WITHOUT ROWID;

-- What an Extension sends to a Project's Channels, as JSON with its title and text, in place of Issues.
ALTER TABLE notifications ADD COLUMN message TEXT;
