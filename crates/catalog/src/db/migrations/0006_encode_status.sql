-- Migration 6: optional encoding as its own state machine (issue #326, design doc 8.2, 10).
-- `encode_status` runs next to `status`; `encode_status_event_id` is the counterpart of
-- `status_event_id`; `encode_detail` holds the reason for SKIPPED/FAILED.
-- Rows that were encoded before v0.7 (`encode_profile` set) count as DONE.
ALTER TABLE videos ADD COLUMN encode_status TEXT NOT NULL DEFAULT 'NONE';
ALTER TABLE videos ADD COLUMN encode_status_event_id TEXT;
ALTER TABLE videos ADD COLUMN encode_detail TEXT;
UPDATE videos SET encode_status = 'DONE' WHERE encode_profile IS NOT NULL;
CREATE INDEX idx_videos_encode_status ON videos(encode_status);
