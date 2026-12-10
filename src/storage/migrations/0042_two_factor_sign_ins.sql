-- When the User last signed in with a code of their 2FA, from their app or a recovery code; NULL until they have.
ALTER TABLE two_factor ADD COLUMN signed_in_at INTEGER;
