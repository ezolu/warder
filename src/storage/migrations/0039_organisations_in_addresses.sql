-- The id of an Organisation in the addresses of its pages, where an installation holds many (ADR 0019): short,
-- generated, and never changed. The database makes it, also for the Organisation that was there before.
ALTER TABLE organisations ADD COLUMN public_id TEXT;

UPDATE organisations SET public_id = lower(hex(randomblob(6)));

CREATE UNIQUE INDEX organisations_by_public_id ON organisations (public_id);

CREATE TRIGGER organisations_get_a_public_id AFTER INSERT ON organisations WHEN NEW.public_id IS NULL
BEGIN
    UPDATE organisations SET public_id = lower(hex(randomblob(6))) WHERE id = NEW.id;
END;
