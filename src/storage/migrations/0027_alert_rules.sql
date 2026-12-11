-- Which happenings of a Project's Issues notify which of its Channels. A rule acts only on the entries of
-- `issue_history` with a higher id than `after_history`, which was the last one when it was created, so that it sends
-- nothing about the past.
CREATE TABLE alert_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    name TEXT NOT NULL,
    new_issues INTEGER NOT NULL,
    regressions INTEGER NOT NULL,
    ended_mutes INTEGER NOT NULL,
    is_on INTEGER NOT NULL DEFAULT 1,
    after_history INTEGER NOT NULL
) STRICT;

CREATE INDEX alert_rules_of_project ON alert_rules (project_id);

CREATE TABLE alert_rule_channels (
    rule_id INTEGER NOT NULL REFERENCES alert_rules (id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    PRIMARY KEY (rule_id, channel_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX alert_rules_of_channel ON alert_rule_channels (channel_id);

-- For each rule and Issue, when the last happening that the rule put into a Notification happened. It puts an Issue into
-- one at most once in five minutes.
CREATE TABLE alerted_issues (
    rule_id INTEGER NOT NULL REFERENCES alert_rules (id) ON DELETE CASCADE,
    issue_id INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    alerted_at INTEGER NOT NULL,
    PRIMARY KEY (rule_id, issue_id)
) STRICT, WITHOUT ROWID;

-- The Notifications that wait. One gathers Issues until it is due, while `body` is NULL. Then it gets its `message_id`
-- and `body`, which stay the same however often it is sent, and it is deleted once a receiver took it. `tries` counts the
-- attempts that were started, also those that a crash ended.
CREATE TABLE notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    project_id INTEGER NOT NULL REFERENCES projects (id),
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    is_digest INTEGER NOT NULL,
    due_at INTEGER NOT NULL,
    message_id TEXT,
    body TEXT,
    tries INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE INDEX notifications_of_channel ON notifications (channel_id, due_at);

-- The Issues in each Notification, each with the first happening that put it there and that entry of `issue_history`.
CREATE TABLE notified_issues (
    notification_id INTEGER NOT NULL REFERENCES notifications (id) ON DELETE CASCADE,
    issue_id INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    happening TEXT NOT NULL,
    history_id INTEGER NOT NULL,
    PRIMARY KEY (notification_id, issue_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX notifications_of_issue ON notified_issues (issue_id);

-- How many Notifications each Channel started to gather in the UTC hour that starts at `hour_at`. After three, the rest of
-- that hour go into one digest.
ALTER TABLE channels ADD COLUMN hour_at INTEGER;
ALTER TABLE channels ADD COLUMN in_hour INTEGER NOT NULL DEFAULT 0;

-- What all Notifications of the installation have in common: up to which entry of `issue_history` they were gathered,
-- and since when the Operator has muted them, if they have.
CREATE TABLE notifying (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    read_history INTEGER NOT NULL,
    muted_at INTEGER
) STRICT;

-- What happened before is no news.
INSERT INTO notifying (id, read_history) SELECT 1, coalesce(max(id), 0) FROM issue_history;
