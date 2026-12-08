-- What did not reach a Project. `lost_by` is `warder` for what Warder refused, added up for periods of
-- 10 minutes, and `sdk` for what the SDKs say they dropped, added up for each UTC day. `period_at` is
-- when the period starts. `category` is what SDKs call that kind of data.
CREATE TABLE losses (
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    lost_by TEXT NOT NULL,
    period_at INTEGER NOT NULL,
    category TEXT NOT NULL,
    reason TEXT NOT NULL,
    quantity INTEGER NOT NULL,
    PRIMARY KEY (project_id, lost_by, period_at, category, reason)
) STRICT, WITHOUT ROWID;

CREATE INDEX losses_by_period ON losses (lost_by, period_at);
