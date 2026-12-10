-- A Closed Organisation takes no data, sends nothing and has its pages shut, until it is opened again (ADR 0018). When
-- it was closed; NULL while it is open.
ALTER TABLE organisations ADD COLUMN closed_at INTEGER;
