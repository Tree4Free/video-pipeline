-- Migration 4: source audio/video bit rate for the quality comparison (issue #234, design doc 8.2).
-- `src_audio_channels`/`src_audio_bitrate` come from the best audio stream (most channels, then
-- highest bit rate), `src_video_bitrate` = total bit rate minus known audio bit rates.
-- Rows probed before this migration stay NULL until `vp-catalog rebuild` replays the events.
ALTER TABLE videos ADD COLUMN src_audio_channels INTEGER;
ALTER TABLE videos ADD COLUMN src_audio_bitrate  INTEGER;
ALTER TABLE videos ADD COLUMN src_video_bitrate  INTEGER;
