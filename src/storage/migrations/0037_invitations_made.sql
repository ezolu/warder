-- When each Invitation, and each new link for one, was made, so that an Extension can limit how many an Organisation
-- makes in 24 hours (ADR 0017). Older rows are deleted with the next one.
CREATE TABLE invitations_made (
    id INTEGER PRIMARY KEY,
    organisation_id INTEGER NOT NULL REFERENCES organisations (id),
    made_at INTEGER NOT NULL
) STRICT;

CREATE INDEX invitations_made_by_time ON invitations_made (organisation_id, made_at);
