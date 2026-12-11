-- The account that Warder made with each certificate authority, by the address of its ACME directory.
-- `credentials` is JSON with the account's private key.
CREATE TABLE acme_accounts (
    directory TEXT PRIMARY KEY,
    credentials TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

-- The last certificate from each authority for each host.
CREATE TABLE certificates (
    directory TEXT NOT NULL,
    host TEXT NOT NULL,
    -- PKCS #8.
    private_key BLOB NOT NULL,
    -- In PEM, the host's own certificate first.
    chain TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (directory, host)
) STRICT;
