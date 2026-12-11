-- How long data is kept, and the limits that protect the disk, as the Operator set them (ADRs 0008, 0018). Without a row,
-- the defaults hold. The free-space floor and the Log disk cap are in bytes; without a cap, only age removes Logs.
CREATE TABLE keeping (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    event_days INTEGER NOT NULL,
    log_days INTEGER NOT NULL,
    free_space_floor INTEGER NOT NULL,
    log_disk_cap INTEGER
) STRICT;

-- Events expire by when they arrived, one Project after the other.
CREATE INDEX events_by_arrival ON events (project_id, received_at);

-- When an Event with the name last arrived, to the start of its UTC day, so that a name leaves the filters once its
-- Events have expired. It changes at most once a day.
ALTER TABLE event_names ADD COLUMN seen_at INTEGER NOT NULL DEFAULT 0;

UPDATE event_names SET seen_at = coalesce((
    SELECT max(received_at) - max(received_at) % (24 * 60 * 60 * 1000) FROM events
    WHERE events.project_id = event_names.project_id AND events.environment = event_names.name
), 0);
