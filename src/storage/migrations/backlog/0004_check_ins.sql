-- Check-ins have a queue of their own, which is processed ahead of the other.
ALTER TABLE envelopes ADD COLUMN is_check_in INTEGER NOT NULL DEFAULT 0;

DROP INDEX envelopes_by_project;
-- Finds whose envelopes wait in a queue, and the oldest of each Project. SQLite adds the id at its end.
CREATE INDEX envelopes_by_project ON envelopes (is_check_in, organisation_id, project_id);
