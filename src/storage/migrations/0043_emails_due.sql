-- The emails that an Extension sends, each kept in the transaction of its own change, until the mail server has taken
-- it. They wait behind the core's own, which wait in memory.
CREATE TABLE emails_due (
    id INTEGER PRIMARY KEY,
    -- The Organisation that it is about, or NULL for a User alone. None is sent while it is closed.
    organisation_id INTEGER,
    to_address TEXT NOT NULL,
    subject TEXT NOT NULL,
    text TEXT NOT NULL,
    -- How often the mail server did not take it.
    failures INTEGER NOT NULL DEFAULT 0,
    -- It is not tried before then, in milliseconds since 1970.
    not_before INTEGER NOT NULL
) STRICT;

CREATE INDEX emails_due_in_turn ON emails_due (not_before, id);
