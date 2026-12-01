-- Migration 5: ID of the event/command that last changed `videos.status` (issue #251, design doc 8.2).
-- Lets the analyzer tell whether an ENCODE_QUEUED status was caused by its own `vp.job.retry` (#249).
-- Rows projected before this migration stay NULL until `vp-catalog rebuild` replays the events.
ALTER TABLE videos ADD COLUMN status_event_id TEXT;
