-- Whether a Channel sends, and why it does not (ADR 0024).
--
-- `destination` is the key of where it sends, in `destinations`: Channels with the same one wait for each other there.
-- After a temporary failure, the whole Channel waits until `paused_until`. `failures` counts those in a row, and
-- `failing_since` is the first of them, for the stop after a day. `failed_with` is what came of the last one, as JSON.
-- A stopped Channel has `stopped_at` and, as JSON, why. `digest_next` says that what waited goes out together, once the
-- Channel sends again. `spaced_until` lets it send 5 quickly and then one every 10 seconds: it goes on by 10 seconds with
-- each, and nothing is sent while it is more than 40 seconds ahead. `dropped` counts what waited for a day.
ALTER TABLE channels ADD COLUMN destination TEXT NOT NULL DEFAULT '';
ALTER TABLE channels ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channels ADD COLUMN failing_since INTEGER;
ALTER TABLE channels ADD COLUMN failed_with TEXT;
ALTER TABLE channels ADD COLUMN paused_until INTEGER;
ALTER TABLE channels ADD COLUMN stopped_at INTEGER;
ALTER TABLE channels ADD COLUMN stopped_for TEXT;
ALTER TABLE channels ADD COLUMN digest_next INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channels ADD COLUMN spaced_until INTEGER;
ALTER TABLE channels ADD COLUMN dropped INTEGER NOT NULL DEFAULT 0;

-- Those from before share theirs with no other, until their address changes.
UPDATE channels SET destination = 'channel:' || id;

-- What a receiver asked for: until when nothing is sent there. Channels of any Organisation that send to the same place
-- share it, as they share the receiver. `next_at` is the earliest time for the next message, for receivers that want
-- time between two.
CREATE TABLE destinations (
    key TEXT PRIMARY KEY,
    asked_until INTEGER,
    next_at INTEGER
) STRICT, WITHOUT ROWID;
