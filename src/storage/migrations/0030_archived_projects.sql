-- An Archived Project takes no new data and can only be read (ADR 0012). When it was archived, and who did it: the id of
-- the Member, and the name that they had. All three are NULL while it is active.
ALTER TABLE projects ADD COLUMN archived_at INTEGER;
ALTER TABLE projects ADD COLUMN archived_by INTEGER;
ALTER TABLE projects ADD COLUMN archived_by_name TEXT;
