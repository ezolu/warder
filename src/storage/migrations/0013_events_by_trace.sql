-- Finds the Issues that have an Event in a trace, one after the other, and the latest of those Events.
CREATE INDEX events_by_trace ON events (organisation_id, trace_id, issue_id) WHERE trace_id IS NOT NULL;
