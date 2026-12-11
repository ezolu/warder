-- Who an email Channel sends to (ADR 0023): a Member, by the id of their membership, or another address. A Member's
-- address is looked up whenever an email is sent, so that it follows them; once they are no longer a Member, the
-- Channel sends nothing until it has another recipient. `recipient_name` is the name that the Member had when they were
-- chosen, for when they are gone.
ALTER TABLE channels ADD COLUMN recipient_member INTEGER;
ALTER TABLE channels ADD COLUMN recipient_name TEXT;
ALTER TABLE channels ADD COLUMN recipient_address TEXT;

CREATE INDEX channels_of_recipient ON channels (recipient_member) WHERE recipient_member IS NOT NULL;

-- Whether the Member wants this Organisation's Notifications by email.
ALTER TABLE members ADD COLUMN notification_emails INTEGER NOT NULL DEFAULT 1;

-- The installation's mail server pauses as one, behind the row `limited:email`: `failures` counts its failures in a row,
-- and `failed_with` is what came of the last one, as JSON.
ALTER TABLE destinations ADD COLUMN failures INTEGER NOT NULL DEFAULT 0;
ALTER TABLE destinations ADD COLUMN failed_with TEXT;
