-- One UTC day of one Project's Logs (ADR 0020). The file's name says which, so no row repeats whose it is.

-- `id` is the microsecond of the day, times 65,536, plus a counter for Logs of the same microsecond. So
-- rows, and whatever finds them in an index, come in the order of time.
-- `message` and `attributes`, which is a JSON object, are compressed with the dictionary if they are a
-- BLOB. Text was no smaller that way. What has a column is left out of `attributes`.
CREATE TABLE logs (
    id INTEGER PRIMARY KEY,
    severity INTEGER NOT NULL,
    template INTEGER REFERENCES templates (id),
    environment INTEGER REFERENCES names (id),
    release INTEGER REFERENCES names (id),
    trace_id BLOB,
    span_id BLOB,
    message ANY NOT NULL,
    attributes ANY NOT NULL
) STRICT;

CREATE INDEX logs_by_trace ON logs (trace_id) WHERE trace_id IS NOT NULL;
-- The Logs of one template are a Log pattern.
CREATE INDEX logs_by_template ON logs (template) WHERE template IS NOT NULL;

CREATE TABLE templates (
    id INTEGER PRIMARY KEY,
    template TEXT NOT NULL UNIQUE
) STRICT;

-- Of Environments and Releases.
CREATE TABLE names (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
) STRICT;

-- The words of each message. Its `rowid` is the Log's `id`. It does not keep the message itself.
CREATE VIRTUAL TABLE words USING fts5 (
    message,
    content = '',
    columnsize = 0,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- The Attributes that the application sets. `value` is the start of a text, a number, or x'00' and x'01'
-- for false and true. A list has a row for each value in it.
CREATE TABLE attribute_values (
    key INTEGER NOT NULL REFERENCES attribute_keys (id),
    value ANY NOT NULL,
    log INTEGER NOT NULL,
    PRIMARY KEY (key, value, log)
) STRICT, WITHOUT ROWID;

CREATE TABLE attribute_keys (
    id INTEGER PRIMARY KEY,
    key TEXT NOT NULL UNIQUE
) STRICT;

-- The batches whose Logs are here, each by a hash of it, so that none is stored twice.
CREATE TABLE batches (
    hash BLOB PRIMARY KEY
) STRICT, WITHOUT ROWID;

-- Has one row. It never changes, as nothing could be read without it.
CREATE TABLE dictionary (
    dictionary BLOB NOT NULL
) STRICT;
