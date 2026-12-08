-- Finds whose envelopes wait, and the oldest of each Project. SQLite adds the id at its end.
CREATE INDEX envelopes_by_project ON envelopes (organisation_id, project_id);
