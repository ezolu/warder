-- Requests of Users to sign in with another email address, until they expire. The token itself is only in the link that is
-- emailed to the new address, `email`, which is stored in lower case. A request that was used or replaced, or that ended
-- for another reason, stays with `has_ended`, because it still counts towards how many a User can make. `delivery` is
-- 'unsent' until the mail server has taken the email, and then 'sent'.
CREATE TABLE address_changes (
    token_hash BLOB PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    email TEXT NOT NULL,
    has_ended INTEGER NOT NULL DEFAULT 0 CHECK (has_ended IN (0, 1)),
    delivery TEXT NOT NULL DEFAULT 'unsent' CHECK (delivery IN ('unsent', 'sent')),
    expires_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX address_changes_of_user ON address_changes (user_id);
