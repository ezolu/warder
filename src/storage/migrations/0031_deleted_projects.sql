-- A deleted Project is pending deletion until it is purged, and an Owner can restore it until then (ADR 0013). When it
-- was deleted, and who did it: the id of the Member, and the name that they had. All three are NULL unless it is pending
-- deletion. Whether it was archived stays in the columns for that, so that it returns as it was.
ALTER TABLE projects ADD COLUMN deleted_at INTEGER;
ALTER TABLE projects ADD COLUMN deleted_by INTEGER;
ALTER TABLE projects ADD COLUMN deleted_by_name TEXT;
