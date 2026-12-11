-- Where an installation holds many Organisations, they share its mail server (ADR 0023). Through it, an address that is
-- no Member's gets nothing from an Organisation before its reader confirms, and its reader can stop every email of that
-- Organisation. One row for each address that an Organisation asked, or that stopped it.
--
-- `asked_by` is the email address of whoever asked last, at `asked_at`; `requests` counts those since it last
-- confirmed. `confirmed_at` is set while it is confirmed, `stopped_at` while it has stopped the emails. The link to stop
-- is no random token but a keyed hash of the row's id and `stop_salt`, as every email to the address needs it, and it
-- has to keep working. The key is `stop_key` in `notifying`.
CREATE TABLE email_recipients (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    address TEXT NOT NULL,
    stop_salt BLOB NOT NULL,
    asked_by TEXT,
    asked_at INTEGER,
    requests INTEGER NOT NULL DEFAULT 0,
    confirmed_at INTEGER,
    stopped_at INTEGER,
    UNIQUE (organisation_id, address)
) STRICT;

-- The links to confirm, each by the hash of its token. They work for 7 days, and confirming uses up all of an address.
CREATE TABLE confirmation_links (
    token_hash BLOB PRIMARY KEY,
    recipient_id INTEGER NOT NULL REFERENCES email_recipients (id) ON DELETE CASCADE,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    expires_at INTEGER NOT NULL
) STRICT;

CREATE INDEX confirmation_links_of_recipient ON confirmation_links (recipient_id);

ALTER TABLE notifying ADD COLUMN stop_key BLOB;

UPDATE notifying SET stop_key = randomblob(32);

-- Whether an email Channel sends through the installation's mail server where there are many Organisations. Then an
-- address confirms first, and the hourly limit before a digest counts for its recipient across the Organisation's
-- Projects, in `recipient_hours`, and not in the row of the Channel.
ALTER TABLE channels ADD COLUMN shared_sender INTEGER NOT NULL DEFAULT 0;

-- How many Notifications the Channels of an Organisation started to gather for one recipient, `member:<id>` or
-- `address:<address>`, in the UTC hour that starts at `hour_at`.
CREATE TABLE recipient_hours (
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    recipient TEXT NOT NULL,
    hour_at INTEGER NOT NULL,
    in_hour INTEGER NOT NULL,
    PRIMARY KEY (organisation_id, recipient)
) STRICT;
