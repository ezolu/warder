-- Batches are numbered in the order in which they were stored, from 1. The main database keeps the number up
-- to which they are counted, so a batch that is known already, but has a higher one, is still to be counted.
ALTER TABLE batches ADD COLUMN number INTEGER NOT NULL DEFAULT 0;
