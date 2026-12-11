-- A link through which a User sets a new password, once. The token itself is only in the link.
-- `purpose` is what the link was made for, which decides what else using it does.
CREATE TABLE password_links (
    token_hash BLOB PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    purpose TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX password_links_of_user ON password_links (user_id);
