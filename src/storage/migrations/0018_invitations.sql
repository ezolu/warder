-- Offers to join an Organisation, until they are used or revoked. The token itself is only in the link. `email` is stored
-- in lower case. `inviter` is the id of the Member who made the offer, and `inviter_name` the name that they had then,
-- for when they have left. `delivery` is how the link gets to the person: 'shown' to the inviter to pass on, or by
-- email, which is 'unsent' until the mail server has taken it and then 'sent'.
CREATE TABLE invitations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    email TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('owner', 'admin', 'contributor', 'viewer')),
    inviter INTEGER NOT NULL,
    inviter_name TEXT NOT NULL,
    token_hash BLOB NOT NULL UNIQUE,
    delivery TEXT NOT NULL CHECK (delivery IN ('shown', 'unsent', 'sent')),
    expires_at INTEGER NOT NULL,
    UNIQUE (organisation_id, email)
) STRICT;
