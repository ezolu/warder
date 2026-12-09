-- How many bytes of Logs an envelope has, as ADR 0017 counts them, which ingest found as it read them. What waits is
-- counted from this when Warder starts, without reading the Logs again.
ALTER TABLE envelopes ADD COLUMN log_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE kept_while_updating ADD COLUMN log_bytes INTEGER NOT NULL DEFAULT 0;
