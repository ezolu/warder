-- When the Log disk cap last made the oldest days of Logs go, for the Operator (ADR 0008). There is no row until it has.
CREATE TABLE log_disk_cap_reached (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    reached_at INTEGER NOT NULL
) STRICT;
