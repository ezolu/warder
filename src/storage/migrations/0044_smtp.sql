-- The mail server that an Operator set in Settings (ADR 0033). Without a row, there is none. The password is encrypted
-- with the Installation key (ADR 0034), and is there exactly if there is a user name.
CREATE TABLE smtp (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    security TEXT NOT NULL,
    username TEXT,
    password BLOB,
    from_address TEXT NOT NULL,
    CHECK ((username IS NULL) = (password IS NULL))
) STRICT;
