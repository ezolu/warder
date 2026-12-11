-- How the Events of an Issue divide over the values of each Tag. It changes in the transaction that stores an Event,
-- and stays when Events are deleted. `src/events/breakdown.rs` says which values have a row: `events` minus `missed`
-- is how many Events were counted for this one, and the sum of `events` is how many have a Tag with this key.
CREATE TABLE issue_tags (
    issue_id INTEGER NOT NULL REFERENCES issues (id),
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    events INTEGER NOT NULL,
    missed INTEGER NOT NULL,
    PRIMARY KEY (issue_id, key, value)
) STRICT, WITHOUT ROWID;

-- Events from before this. What does not fit is added to the rarest value that does, as missed.
WITH counted AS (
    SELECT events.issue_id, key, if(length(value) > 200, substr(value, 1, 200) || '…', value) AS shown,
        events.organisation_id, count(*) AS events
    FROM event_tags JOIN events ON events.id = event_tags.event
    GROUP BY events.issue_id, key, shown
), ranked AS (
    SELECT *, row_number() OVER (PARTITION BY issue_id, key ORDER BY events DESC, shown) AS place,
        dense_rank() OVER (PARTITION BY issue_id ORDER BY key) AS key_place,
        sum(events) OVER (
            PARTITION BY issue_id, key ORDER BY events DESC, shown ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING
        ) AS after
    FROM counted
)
INSERT INTO issue_tags (issue_id, key, value, organisation_id, events, missed)
SELECT issue_id, key, shown, organisation_id, events + if(place = 30, coalesce(after, 0), 0),
    if(place = 30, coalesce(after, 0), 0)
FROM ranked WHERE place <= 30 AND key_place <= 100;
