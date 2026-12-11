-- What each Organisation sent that Warder answered `200` for, ever: Events, and bytes of Logs (ADR 0017). It only goes
-- up, whatever expires, is set aside or is purged later. An envelope is counted here as it leaves the Backlog, in
-- whatever way, so what waits there is added to it when Warder starts.
CREATE TABLE taken_totals (
    organisation_id INTEGER NOT NULL PRIMARY KEY,
    events INTEGER NOT NULL,
    log_bytes INTEGER NOT NULL
) STRICT;

-- The same for each Project and UTC hour, by when the envelopes arrived. Hours older than 35 days expire, those of one
-- Project after the other, so the key is all the index they need.
CREATE TABLE taken_hours (
    organisation_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL,
    hour_at INTEGER NOT NULL,
    events INTEGER NOT NULL,
    log_bytes INTEGER NOT NULL,
    PRIMARY KEY (project_id, hour_at)
) STRICT, WITHOUT ROWID;

-- The last envelope of each Project that is counted above. The envelopes of a Project leave the Backlog in the order of
-- their ids, and the main database and the Backlog do not commit together, so one that is processed again is not
-- counted again.
CREATE TABLE counted_envelopes (
    project_id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL,
    envelope INTEGER NOT NULL
) STRICT;
