-- The authenticator app of a User who has 2FA. `secret` is the key that the app has too. Codes are made from it and the
-- time, in steps of 30 seconds, and `last_step` is that of the last code that was used: no code up to there works again.
CREATE TABLE two_factor (
    user_id INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    secret BLOB NOT NULL,
    last_step INTEGER NOT NULL,
    since INTEGER NOT NULL
) STRICT;

-- Codes for when the app is lost, until they are used. The codes themselves are shown once.
CREATE TABLE recovery_codes (
    user_id INTEGER NOT NULL REFERENCES two_factor (user_id) ON DELETE CASCADE,
    code_hash BLOB NOT NULL,
    PRIMARY KEY (user_id, code_hash)
) STRICT, WITHOUT ROWID;

-- Whether every Member needs 2FA.
ALTER TABLE organisations ADD COLUMN requires_2fa INTEGER NOT NULL DEFAULT 0 CHECK (requires_2fa IN (0, 1));
